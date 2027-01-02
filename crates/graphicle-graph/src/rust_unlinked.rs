//! The Rust calls written as a path that end on no function in the graph
//! (#133): kept on the calling node when the graph is built, and counted in
//! the answers that list a function's callers, so that a short list can be
//! told from a complete one.
use crate::{
    extractors::rust::{path_type, standard_root, type_last_segment},
    graph::Graph,
    record::Properties,
    serve_text::sanitize,
    symbol_resolution::RustPaths,
};
use rustc_hash::FxHashMap;
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// The calling node's list: `name` of the function called, its `path` as
/// written, the `type` the path names if it names one, and `at`, the line.
pub(crate) const FIELD: &str = "_rust_unlinked_calls";
/// How many places a note names.
const PLACES: usize = 5;

/// One call as the extractor recorded it.
pub(crate) struct PathCall<'a> {
    pub caller: &'a str,
    pub callee: &'a str,
    pub qualifier: &'a str,
    /// The first segment of the full path, when the file says it.
    pub root: &'a str,
    /// The type behind `Self` or an alias; `""` for a type parameter.
    pub typ: Option<&'a str>,
    pub file: &'a str,
    pub line: &'a str,
}
impl PathCall<'_> {
    /// The entry to keep, with its caller. `None` for a call that names no
    /// function of this project: a constructor, a generic parameter's
    /// method, the standard library or a published crate.
    pub(crate) fn entry(&self, paths: &RustPaths) -> Option<(String, Value)> {
        let head = match self.root {
            "" => crate::extractors::rust::first_segment(self.qualifier),
            root => root,
        };
        let constructs = self.callee.chars().next().is_some_and(char::is_uppercase);
        if constructs
            || self.caller.is_empty()
            || self.qualifier.is_empty()
            || self.typ == Some("")
            || standard_root(head)
            || paths.published(head, self.file)
        {
            return None;
        }
        let typ = self
            .typ
            .map(str::to_string)
            .or_else(|| path_type(self.qualifier));
        let mut entry = json!({"name":self.callee,"path":self.qualifier,"at":self.line});
        if let Some(typ) = typ {
            entry["type"] = json!(typ);
        }
        Some((self.caller.to_string(), entry))
    }
}
/// Keep `calls` on the nodes that make them, by line.
pub(crate) fn keep(nodes: &mut [Value], calls: Vec<(String, Value)>) {
    if calls.is_empty() {
        return;
    }
    let mut by_caller: FxHashMap<String, Vec<Value>> = FxHashMap::default();
    for (caller, entry) in calls {
        by_caller.entry(caller).or_default().push(entry);
    }
    for node in nodes {
        let Some(mut entries) = node["id"].as_str().and_then(|id| by_caller.remove(id)) else {
            continue;
        };
        if let Some(Value::Array(known)) = node.get_mut(FIELD).map(Value::take) {
            entries.extend(known);
        }
        let text = |entry: &Value, key: &str| entry[key].as_str().unwrap_or("").to_string();
        entries.sort_by_cached_key(|entry| {
            let at = text(entry, "at");
            let line = at.trim_start_matches('L').parse::<u64>().unwrap_or(0);
            (line, text(entry, "path"), text(entry, "name"))
        });
        entries.dedup();
        node[FIELD] = Value::Array(entries);
    }
}
/// A function that may be called by path: its name and, for a method, the
/// types whose path can lead to it.
pub(crate) struct Callee {
    name: String,
    types: Option<BTreeSet<String>>,
}
impl Callee {
    /// The function of a node, by its `label` and `source_file`. `owners`
    /// gives the labels of a method's type or trait and of the types and
    /// traits it implements or is implemented by.
    pub(crate) fn of(
        label: &str,
        file: &str,
        owners: impl FnOnce() -> Vec<String>,
    ) -> Option<Self> {
        let name = label.strip_suffix("()").filter(|_| file.ends_with(".rs"))?;
        Some(match name.strip_prefix('.') {
            Some(name) => Self {
                name: name.to_string(),
                types: Some(owners().iter().map(|of| type_last_segment(of)).collect()),
            },
            None => Self {
                name: name.to_string(),
                types: None,
            },
        })
    }
    fn is(&self, entry: &Value) -> bool {
        entry["name"] == self.name.as_str()
            && match (&self.types, entry["type"].as_str()) {
                (Some(types), Some(typ)) => types.contains(typ),
                (None, None) => true,
                _ => false,
            }
    }
    /// Whether one of a node's `entries` names this function.
    pub(crate) fn any(&self, entries: &Value) -> bool {
        let mut entries = entries.as_array().into_iter().flatten();
        entries.any(|entry| self.is(entry))
    }
    /// The line an answer adds when calls that name this function were not
    /// linked, among the calling `nodes` (each its file and its list).
    pub(crate) fn note<'a>(
        &self,
        nodes: impl Iterator<Item = (&'a Value, &'a Value)>,
    ) -> Option<String> {
        let mut places = vec![];
        for (file, entries) in nodes {
            let file = file.as_str().unwrap_or("");
            for entry in entries.as_array().into_iter().flatten() {
                if self.is(entry) {
                    let text = |key: &str| entry[key].as_str().unwrap_or("");
                    let line = text("at").trim_start_matches('L').parse::<u64>();
                    places.push((file, line.unwrap_or(0), text("path")));
                }
            }
        }
        if places.is_empty() {
            return None;
        }
        places.sort_unstable();
        let (calls, name) = match places.len() {
            1 => ("call", "names"),
            _ => ("calls", "name"),
        };
        let mut note = format!(
            "Note: {} {calls} that {name} a `{}` by path could not be linked, so callers may be missing: {}",
            places.len(),
            sanitize(&self.name),
            places
                .iter()
                .take(PLACES)
                .map(|(file, line, path)| {
                    let written = format!("{file}:L{line} {path}::{}", self.name);
                    sanitize(&written)
                })
                .collect::<Vec<_>>()
                .join(", ")
        );
        if places.len() > PLACES {
            note.push_str(&format!(", and {} more", places.len() - PLACES));
        }
        Some(note)
    }
}
/// The note for node `i` of a graph, when `relations` ask for calls.
pub(crate) fn note(g: &Graph, i: usize) -> Option<String> {
    let text = |i: usize, key: &str| {
        let value = Properties::get(&g.nodes[i].attributes, key);
        value.and_then(Value::as_str).unwrap_or("").to_string()
    };
    let linked = |a: usize, b: usize, relations: &[&str]| {
        let edges = g.edges_between(&g.nodes[a].id, &g.nodes[b].id);
        edges.into_iter().any(|e| {
            Properties::get(&e.attributes, "relation")
                .and_then(Value::as_str)
                .is_some_and(|r| relations.contains(&r))
        })
    };
    let related = |i: usize, relations: &[&str]| {
        let mut found = vec![];
        for incoming in [false, true] {
            for other in crate::serve_search::neighbors(g, i, incoming) {
                let (a, b) = if incoming { (other, i) } else { (i, other) };
                if linked(a, b, relations) {
                    found.push(other);
                }
            }
        }
        found
    };
    let callee = Callee::of(&text(i, "label"), &text(i, "source_file"), || {
        let mut owners = related(i, &["method"]);
        for owner in owners.clone() {
            owners.extend(related(owner, &["implements", "inherits"]));
        }
        owners.into_iter().map(|o| text(o, "label")).collect()
    })?;
    let counted = g.nodes.iter().enumerate().filter_map(|(n, node)| {
        let entries = Properties::get(&node.attributes, FIELD)?;
        Some((
            n,
            Properties::get(&node.attributes, "source_file")?,
            entries,
        ))
    });
    // A caller the answer lists is not missing.
    let listed = |n: usize| n == i || linked(n, i, &["calls"]);
    callee.note(
        counted
            .filter(|(n, _, entries)| callee.any(entries) && !listed(*n))
            .map(|(_, file, entries)| (file, entries)),
    )
}
