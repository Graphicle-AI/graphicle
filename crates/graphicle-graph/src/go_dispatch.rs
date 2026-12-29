// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/go_dispatch.py
//! Member-level interface dispatch for Go. Go types satisfy an interface
//! implicitly, so the `implements` pairs are inferred from method sets and
//! handed to [`crate::interface_dispatch`], which links each interface method
//! to the implementers' methods with `dispatches_to`; the inferred pairs are
//! not added to the graph.
//!
//! A named type implements an interface when its methods (value and pointer
//! receivers alike) include every method name the interface requires. Both
//! ends are declared in a `.go` file; an interface with no methods or with a
//! type set is skipped; one that embeds an interface outside the corpus is
//! skipped; an unexported requirement is matched only in the interface's own
//! directory; and an interface matched by more than ten types is skipped.
use crate::{
    Result,
    extract::per_file::PerFile,
    interface_dispatch::{declared_in, method_label},
    resolver_registry::{Rec, rs},
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{Map, Value, json};
use std::{collections::BTreeSet, path::Path};

const GO_SUFFIXES: &[&str] = &[".go"];
const MAX_IMPLICIT_IMPLEMENTERS: usize = 10;
/// The most interfaces embedded one in the other whose methods are put
/// together. An interface embedded deeper has no known method set.
const MAX_EMBEDDED_LEVELS: usize = 800;

/// How many levels of embedded interfaces stand below `interface`; `None`
/// when its method set is not known: something it embeds, however far down,
/// is no interface of the corpus, embeds itself, or stands more than
/// [`MAX_EMBEDDED_LEVELS`] below. Each interface is settled once in `levels`,
/// and without recursion: one file can hold a chain of any length.
fn embedded_levels<'a>(
    interface: &'a str,
    interfaces: &FxHashMap<&'a str, &Value>,
    embeds: &FxHashMap<&'a str, Vec<&'a str>>,
    levels: &mut FxHashMap<&'a str, Option<usize>>,
) -> Option<usize> {
    fn above(outer: Option<usize>, inner: Option<usize>) -> Option<usize> {
        inner
            .filter(|&inner| inner < MAX_EMBEDDED_LEVELS)
            .and_then(|inner| outer.map(|outer| outer.max(inner + 1)))
    }
    if let Some(&known) = levels.get(interface) {
        return known;
    }
    // The interfaces being settled: the next embedded one to look at and the
    // levels found so far.
    let mut open = vec![(interface, 0, Some(0))];
    let mut active = FxHashSet::default();
    active.insert(interface);
    while let Some((name, next, found)) = open.last_mut() {
        let Some(&embedded) = embeds.get(*name).and_then(|inner| inner.get(*next)) else {
            let (name, found) = (*name, *found);
            open.pop();
            active.remove(name);
            levels.insert(name, found);
            match open.last_mut() {
                Some((_, _, outer)) => *outer = above(*outer, found),
                None => return found,
            }
            continue;
        };
        *next += 1;
        if !interfaces.contains_key(embedded) || active.contains(embedded) {
            *found = None;
        } else if let Some(&known) = levels.get(embedded) {
            *found = above(*found, known);
        } else {
            active.insert(embedded);
            open.push((embedded, 0, Some(0)));
        }
    }
    None
}

/// The methods an implementer of `interface` needs: its own and those of
/// every interface it embeds ([`embedded_levels`] knows they are all known).
fn required<'a>(
    interface: &'a str,
    method_names: &FxHashMap<&'a str, BTreeSet<String>>,
    embeds: &FxHashMap<&'a str, Vec<&'a str>>,
) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut seen = FxHashSet::default();
    let mut waiting = vec![interface];
    while let Some(interface) = waiting.pop() {
        if seen.insert(interface) {
            names.extend(method_names.get(interface).into_iter().flatten().cloned());
            waiting.extend(embeds.get(interface).into_iter().flatten().copied());
        }
    }
    names
}

fn is_go_interface(node: &Value) -> bool {
    node["metadata"]["language"] == "go" && node["metadata"]["kind"] == "interface"
}

pub fn resolve_go_interface_dispatch(
    per_file: &[Value],
    nodes: &[Value],
    edges: &mut Vec<Value>,
) -> Result<()> {
    resolve_go_interface_dispatch_any(per_file, nodes, edges)
}

/// [`resolve_go_interface_dispatch`] over the per-file results and the edges
/// in either form.
pub fn resolve_go_interface_dispatch_any<P: PerFile, E: Rec>(
    per_file: &[P],
    nodes: &[Value],
    edges: &mut Vec<E>,
) -> Result<()> {
    let inferred = implicit_implements(nodes, edges);
    if inferred.is_empty() {
        return Ok(());
    }
    let base = edges.len();
    let count = inferred.len();
    edges.extend(inferred.into_iter().map(|(source, target)| {
        let mut edge = Map::new();
        edge.insert("source".into(), json!(source));
        edge.insert("target".into(), json!(target));
        edge.insert("relation".into(), json!("implements"));
        E::from_object(edge)
    }));
    let result = crate::interface_dispatch::resolve_interface_dispatch_any(
        per_file,
        nodes,
        edges,
        GO_SUFFIXES,
    );
    // The inferred pairs only feed the mechanism.
    edges.drain(base..base + count);
    result
}

/// The `(implementer, interface)` pairs the method sets imply.
fn implicit_implements<E: Rec>(nodes: &[Value], edges: &[E]) -> Vec<(String, String)> {
    let interfaces = nodes
        .iter()
        .filter(|n| is_go_interface(n) && declared_in(Some(n), GO_SUFFIXES))
        .map(|n| (n["id"].as_str().unwrap_or(""), n))
        .collect::<FxHashMap<_, _>>();
    if interfaces.is_empty() {
        return vec![];
    }
    let by_id = nodes
        .iter()
        .map(|n| (n["id"].as_str().unwrap_or(""), n))
        .collect::<FxHashMap<_, _>>();
    let mut method_names: FxHashMap<&str, BTreeSet<String>> = FxHashMap::default();
    let mut owners: Vec<&str> = vec![];
    let mut embeds: FxHashMap<&str, Vec<&str>> = FxHashMap::default();
    let mut constrained: FxHashSet<&str> = FxHashSet::default();
    for e in edges {
        let (relation, source) = (rs(e, "relation"), rs(e, "source"));
        if relation == "method" {
            if let Some(method) = by_id.get(rs(e, "target"))
                && declared_in(Some(method), GO_SUFFIXES)
            {
                let label = method_label(method);
                if !label.is_empty() {
                    if !method_names.contains_key(source) {
                        owners.push(source);
                    }
                    method_names.entry(source).or_default().insert(label);
                }
            }
        } else if interfaces.contains_key(source) && relation == "embeds" {
            embeds.entry(source).or_default().push(rs(e, "target"));
        } else if interfaces.contains_key(source)
            && relation == "references"
            && rs(e, "context") == "type_constraint"
        {
            constrained.insert(source);
        }
    }
    let directory = |node: &Value| {
        Path::new(node["source_file"].as_str().unwrap_or(""))
            .parent()
            .map(Path::to_path_buf)
    };
    let candidates = owners
        .iter()
        .copied()
        .filter(|owner| {
            !interfaces.contains_key(owner) && declared_in(by_id.get(owner).copied(), GO_SUFFIXES)
        })
        .collect::<Vec<_>>();
    let mut inferred = vec![];
    let mut levels = FxHashMap::default();
    // Interfaces in node order, as upstream's dict of them.
    let mut ordered = interfaces.iter().collect::<Vec<_>>();
    let position = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n["id"].as_str().unwrap_or(""), i))
        .collect::<FxHashMap<_, _>>();
    ordered.sort_by_key(|(id, _)| position.get(*id).copied().unwrap_or(usize::MAX));
    for (&interface, &node) in ordered {
        if constrained.contains(interface)
            || method_names.get(interface).is_none_or(BTreeSet::is_empty)
        {
            continue;
        }
        if embedded_levels(interface, &interfaces, &embeds, &mut levels).is_none() {
            continue;
        }
        let needed = required(interface, &method_names, &embeds);
        if needed.is_empty() {
            continue;
        }
        let package = directory(node);
        let same_package_only = needed
            .iter()
            .any(|name| !name.chars().next().is_some_and(char::is_uppercase));
        let implementers = candidates
            .iter()
            .copied()
            .filter(|owner| {
                needed.is_subset(&method_names[owner])
                    && (!same_package_only
                        || by_id.get(owner).map(|n| directory(n)) == Some(package.clone()))
            })
            .collect::<Vec<_>>();
        if !implementers.is_empty() && implementers.len() <= MAX_IMPLICIT_IMPLEMENTERS {
            inferred.extend(
                implementers
                    .into_iter()
                    .map(|owner| (owner.to_string(), interface.to_string())),
            );
        }
    }
    inferred
}
