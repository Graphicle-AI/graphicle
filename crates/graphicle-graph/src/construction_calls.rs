// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extract.py
//! Construction calls end on the constructor (Graphify 0.9.137, 1ecd1cd3).
//!
//! In Python, JavaScript, TypeScript, PHP and Ruby an extractor writes
//! `new Foo()`, `Foo()` or `Foo.new` as a `calls` edge onto the class. When
//! the class has a constructor of its own, that is the code that runs, so the
//! edge moves onto it. A class without one keeps the edge. Java and C#
//! resolve constructions in passes of their own.
use crate::{
    build, extract,
    path_syntax::{posix_name, posix_parts, suffix},
    resolver_registry::{Rec, rs},
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

/// `_CONSTRUCTION_CTOR_NAME_BY_SUFFIX`, as the label of the constructor's
/// node.
fn constructor_label(source_file: &str) -> Option<&'static str> {
    let suffix = suffix(posix_name(&posix_parts(source_file))).to_lowercase();
    Some(match suffix.as_str() {
        ".py" | ".pyi" => ".__init__()",
        ".js" | ".jsx" | ".mjs" | ".cjs" | ".ts" | ".tsx" | ".mts" | ".cts" => ".constructor()",
        ".php" | ".phtml" => ".__construct()",
        ".rb" => ".initialize()",
        _ => return None,
    })
}

/// Class -> constructor, from the `method` edges: `(class, constructor)`
/// ids. A later node of an id, and a later constructor of a class, win.
fn constructors<'a, E: Rec, F: Rec>(
    nodes: impl Iterator<Item = &'a Value>,
    edges: &'a [E],
    more_edges: &'a [F],
) -> FxHashMap<&'a str, &'a str> {
    let method = |e: (&'a str, &'a str, &'a str)| (e.0 == "method").then_some((e.1, e.2));
    let methods: Vec<(&str, &str)> = edges
        .iter()
        .map(|e| (rs(e, "relation"), rs(e, "source"), rs(e, "target")))
        .chain(
            more_edges
                .iter()
                .map(|e| (rs(e, "relation"), rs(e, "source"), rs(e, "target"))),
        )
        .filter_map(method)
        .collect();
    if methods.is_empty() {
        return FxHashMap::default();
    }
    let by_id: FxHashMap<&str, &Value> = nodes
        .map(|n| (rs(n, "id"), n))
        .filter(|(id, _)| !id.is_empty())
        .collect();
    methods
        .into_iter()
        .filter(|(class, method)| {
            by_id
                .get(class)
                .and_then(|n| constructor_label(rs(*n, "source_file")))
                .is_some_and(|label| by_id.get(method).is_some_and(|n| rs(*n, "label") == label))
        })
        .collect()
}

/// `_redirect_construction_calls_to_constructors`: moves each `calls` edge
/// onto a class with a constructor onto that constructor. The context holds
/// the unchanged files of an incremental run, whose classes the changed files
/// construct. An edge that would make the constructor call itself stays; one
/// whose caller already calls the constructor is dropped.
pub(crate) fn redirect<E: Rec>(
    nodes: &[Value],
    edges: &mut Vec<E>,
    context_nodes: &[Value],
    context_edges: &[Value],
) {
    let constructor_of: FxHashMap<String, String> =
        constructors(nodes.iter().chain(context_nodes), edges, context_edges)
            .into_iter()
            .map(|(class, constructor)| (class.to_owned(), constructor.to_owned()))
            .collect();
    if constructor_of.is_empty() {
        return;
    }
    let constructor_ids: FxHashSet<&str> = constructor_of.values().map(String::as_str).collect();
    // Callers that already call the constructor itself.
    let mut existing: FxHashSet<(String, String)> = edges
        .iter()
        .filter(|e| rs(*e, "relation") == "calls" && constructor_ids.contains(rs(*e, "target")))
        .map(|e| (rs(e, "source").to_owned(), rs(e, "target").to_owned()))
        .collect();
    edges.retain_mut(|e| {
        if rs(e, "relation") != "calls" {
            return true;
        }
        let Some(constructor) = constructor_of.get(rs(e, "target")) else {
            return true;
        };
        let source = rs(e, "source").to_owned();
        if source == *constructor {
            return true;
        }
        if !existing.insert((source, constructor.clone())) {
            return false;
        }
        e.rec_set_str("target", constructor);
        true
    });
}

/// The labels of the classes of `path` that have a constructor, read afresh.
fn classes_with_constructor(path: &std::path::Path) -> BTreeSet<String> {
    let result = extract::extract_file(path, None);
    let list = |key: &str| result[key].as_array().map_or(&[][..], Vec::as_slice);
    let nodes = list("nodes");
    // The file's own nodes may name it in any spelling; the suffix is the
    // same in all of them.
    let found = constructors::<Value, Value>(nodes.iter(), list("edges"), &[]);
    nodes
        .iter()
        .filter(|n| found.contains_key(rs(*n, "id")))
        .map(|n| rs(n, "label").to_owned())
        .collect()
}

/// The unchanged files, as `identity` names them, that construct a class of
/// a changed file which gained or lost its constructor: their stored edge
/// ends on the class, or on the constructor, where a full build has the
/// other. Upstream has no such step (its Java counterpart is
/// `_java_constructor_callers`) and keeps the stale edge until the caller's
/// own file changes.
pub(crate) fn stale_callers(
    targets: &[PathBuf],
    stored_nodes: &[Value],
    stored_edges: &[Value],
    identity: &dyn Fn(&str) -> Option<String>,
) -> BTreeSet<String> {
    let changed: BTreeMap<String, &PathBuf> = targets
        .iter()
        .filter_map(|p| {
            let text = p.to_string_lossy();
            constructor_label(&text.replace('\\', "/"))?;
            Some((identity(&text)?, p))
        })
        .collect();
    if changed.is_empty() {
        return BTreeSet::new();
    }
    // Stored nodes of the changed files: id -> (file, label).
    let mut keys: FxHashMap<&str, Option<&str>> = FxHashMap::default();
    let mut known: FxHashMap<&str, (&str, &str)> = FxHashMap::default();
    for n in stored_nodes {
        let source_file = rs(n, "source_file");
        if source_file.is_empty() || !build::is_ast_tier(n) {
            continue;
        }
        let key = *keys.entry(source_file).or_insert_with(|| {
            let key = identity(source_file)?;
            changed.get_key_value(&key).map(|(k, _)| k.as_str())
        });
        if let Some(key) = key {
            known.insert(rs(n, "id"), (key, rs(n, "label")));
        }
    }
    let constructor_of = constructors::<Value, Value>(
        stored_nodes
            .iter()
            .filter(|n| known.contains_key(rs(*n, "id"))),
        stored_edges,
        &[],
    );
    let class_of: FxHashMap<&str, &str> = constructor_of.iter().map(|(c, m)| (*m, *c)).collect();
    // file -> class label -> (it had a constructor, the files calling it).
    type Called<'a> = BTreeMap<&'a str, (bool, BTreeSet<String>)>;
    let mut called: BTreeMap<&str, Called<'_>> = BTreeMap::new();
    for e in stored_edges {
        if rs(e, "relation") != "calls" || !build::is_ast_tier(e) {
            continue;
        }
        let target = rs(e, "target");
        let class = class_of.get(target).copied().unwrap_or(target);
        let Some(&(file, label)) = known.get(class) else {
            continue;
        };
        // A function or a method, not a class.
        if label.ends_with(')') {
            continue;
        }
        if let Some(caller) = identity(rs(e, "source_file"))
            && !changed.contains_key(&caller)
        {
            let entry = called.entry(file).or_default().entry(label).or_default();
            entry.0 |= constructor_of.contains_key(class);
            entry.1.insert(caller);
        }
    }
    let mut stale = BTreeSet::new();
    for (file, classes) in called {
        let now = classes_with_constructor(changed[file]);
        for (label, (had, callers)) in classes {
            if had != now.contains(label) {
                stale.extend(callers);
            }
        }
    }
    stale
}
