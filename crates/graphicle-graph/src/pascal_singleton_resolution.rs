// Adapted from Graphify 0.9.112 (20b6351c), Apache-2.0; see NOTICE.md.
// Upstream: graphify/pascal_singleton_resolution.py
//! Pascal and Delphi calls through a global object (`DM.Open`, where `DM`
//! is a unit-level `var` holding a data module or form), resolved once the
//! corpus is merged (#3101).
//!
//! The extractor reports the qualifier only when no parameter, local or
//! class field of the routine shadows it. The variable must be declared in
//! the calling file or in a unit its `uses` clause names (visibility is not
//! transitive), and the variable's type, its class and the method must each
//! resolve to one candidate, or nothing is emitted. Unit names are matched
//! against the extracted corpus, not the disk. Only `calls` edges are
//! added, between nodes that already exist.
use crate::{
    Result,
    extract::per_file::PerFile,
    extractors::base::make_id,
    pascal_resolution::PASCAL_SUFFIXES,
    resolver_registry::{Rec, append_edges, edge_record, rs},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

fn is_pascal(source_file: &str) -> bool {
    let lowered = source_file.to_lowercase();
    PASCAL_SUFFIXES.iter().any(|s| lowered.ends_with(s))
}
fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}
fn unit_stem(path: &str) -> String {
    let base = basename(path);
    base.rsplit_once('.')
        .map_or(base, |(stem, _)| stem)
        .to_lowercase()
}
/// The path a per-file result carries, as the extractor wrote it.
fn raw_path_of<P: PerFile>(result: &P) -> Option<String> {
    let first = |records: Option<&[P::R]>| {
        records?
            .iter()
            .map(|r| rs(r, "source_file"))
            .find(|f| !f.is_empty())
            .map(str::to_string)
    };
    first(result.nodes()).or_else(|| first(result.raw_calls()))
}
pub fn resolve_pascal_singleton_calls(
    per_file: &[Value],
    nodes: &[Value],
    edges: &mut Vec<Value>,
) -> Result<()> {
    resolve_pascal_singleton_calls_any(per_file, nodes, edges)
}
/// [`resolve_pascal_singleton_calls`] over the results and edges in either
/// form.
pub fn resolve_pascal_singleton_calls_any<P: PerFile, E: Rec>(
    per_file: &[P],
    nodes: &[Value],
    edges: &mut Vec<E>,
) -> Result<()> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let node_by_id = nodes
        .iter()
        .map(|n| (s(n, "id"), n))
        .collect::<BTreeMap<_, _>>();
    let mut corpus: BTreeSet<String> = BTreeSet::new();
    let mut files_by_stem: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for n in nodes {
        let source_file = s(n, "source_file");
        if is_pascal(&source_file) && corpus.insert(source_file.clone()) {
            files_by_stem
                .entry(unit_stem(&source_file))
                .or_default()
                .push(source_file);
        }
    }
    if corpus.is_empty() {
        return Ok(());
    }
    // A unit the per-file pass did not find on disk leaves an `imports` edge
    // to `make_id(unit name)` with no node yet; only names unique in the
    // corpus are kept.
    let file_by_unit_id = files_by_stem
        .iter()
        .filter_map(|(stem, files)| match files.as_slice() {
            [only] => Some((make_id([stem.as_str()]), only.clone())),
            _ => None,
        })
        .collect::<BTreeMap<_, _>>();
    // A per-file result keeps the extractor's path while merged nodes carry
    // a relative one: match by base name, then by tail, never ambiguously.
    let mut by_name: BTreeMap<String, Vec<&String>> = BTreeMap::new();
    for f in &corpus {
        by_name
            .entry(basename(f).to_lowercase())
            .or_default()
            .push(f);
    }
    let to_corpus = |raw: &str| -> Option<String> {
        let candidates = by_name.get(&basename(raw).to_lowercase())?;
        if let [only] = candidates.as_slice() {
            return Some((*only).clone());
        }
        let normalised = raw.replace('\\', "/").to_lowercase();
        let tails = candidates
            .iter()
            .filter(|c| normalised.ends_with(&format!("/{}", c.replace('\\', "/").to_lowercase())))
            .collect::<Vec<_>>();
        match tails.as_slice() {
            [only] => Some((**only).clone()),
            _ => None,
        }
    };
    let mut globals_of: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for result in per_file {
        let Some(declared) = result.key("global_vars").and_then(Value::as_object) else {
            continue;
        };
        if declared.is_empty() {
            continue;
        }
        if let Some(file) = raw_path_of(result).and_then(|raw| to_corpus(&raw)) {
            let entry = globals_of.entry(file).or_default();
            for (name, ty) in declared {
                if let Some(ty) = ty.as_str() {
                    entry.insert(name.clone(), ty.to_string());
                }
            }
        }
    }
    if globals_of.is_empty() {
        return Ok(());
    }
    let mut declared: BTreeSet<String> = BTreeSet::new();
    let mut uses_of: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut methods_of: BTreeMap<String, BTreeMap<String, BTreeSet<String>>> = BTreeMap::new();
    let mut bases_of: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for e in edges.iter() {
        let (source, target) = (rs(e, "source"), rs(e, "target"));
        match rs(e, "relation") {
            "contains" => {
                declared.insert(target.to_string());
            }
            "imports" => {
                let source_file = node_by_id
                    .get(source)
                    .map(|n| s(n, "source_file"))
                    .unwrap_or_default();
                if !is_pascal(&source_file) {
                    continue;
                }
                let target_node = node_by_id.get(target);
                let target_file = target_node.map(|n| s(n, "source_file")).unwrap_or_default();
                if is_pascal(&target_file) {
                    uses_of.entry(source_file).or_default().insert(target_file);
                    continue;
                }
                let used = file_by_unit_id.get(target).cloned().or_else(|| {
                    let label = target_node.map(|n| s(n, "label")).unwrap_or_default();
                    if label.is_empty() {
                        return None;
                    }
                    match files_by_stem.get(&unit_stem(&label)).map(Vec::as_slice) {
                        Some([only]) => Some(only.clone()),
                        _ => None,
                    }
                });
                if let Some(used) = used.filter(|u| *u != source_file) {
                    uses_of.entry(source_file).or_default().insert(used);
                }
            }
            "method" => {
                let Some(method) = node_by_id.get(target) else {
                    continue;
                };
                let label = s(method, "label");
                let name = label.strip_suffix("()").unwrap_or(&label).to_lowercase();
                methods_of
                    .entry(source.to_string())
                    .or_default()
                    .entry(name)
                    .or_default()
                    .insert(target.to_string());
            }
            "inherits" => bases_of
                .entry(source.to_string())
                .or_default()
                .push(target.to_string()),
            _ => {}
        }
    }
    let mut types_by_name: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for n in nodes {
        let id = s(n, "id");
        let label = s(n, "label");
        if declared.contains(&id)
            && is_pascal(&s(n, "source_file"))
            && !label.is_empty()
            && !label.ends_with("()")
        {
            types_by_name
                .entry(label.to_lowercase())
                .or_default()
                .push(id);
        }
    }
    if types_by_name.is_empty() {
        return Ok(());
    }
    let empty = BTreeSet::new();
    let visible_type = |qualifier: &str, from: &str| -> Option<String> {
        let units = std::iter::once(from).chain(
            uses_of
                .get(from)
                .unwrap_or(&empty)
                .iter()
                .map(String::as_str),
        );
        let found = units
            .filter_map(|unit| globals_of.get(unit)?.get(qualifier).cloned())
            .collect::<BTreeSet<_>>();
        (found.len() == 1).then(|| found.into_iter().next().unwrap())
    };
    let class_for = |type_name: &str, from: &str| -> Option<String> {
        let candidates = types_by_name.get(type_name)?;
        if let [only] = candidates.as_slice() {
            return Some(only.clone());
        }
        let visible = uses_of.get(from).unwrap_or(&empty);
        let scoped = candidates
            .iter()
            .filter(|id| {
                node_by_id
                    .get(*id)
                    .is_some_and(|n| visible.contains(&s(n, "source_file")))
            })
            .collect::<Vec<_>>();
        match scoped.as_slice() {
            [only] => Some((*only).clone()),
            _ => None,
        }
    };
    // The method on the class or, failing that, its nearest ancestor.
    let method_for = |class: &str, name: &str| -> Option<String> {
        let mut seen = BTreeSet::new();
        let mut queue = VecDeque::from([class.to_string()]);
        while let Some(current) = queue.pop_front() {
            if !seen.insert(current.clone()) {
                continue;
            }
            if let Some(candidates) = methods_of.get(&current).and_then(|m| m.get(name)) {
                return (candidates.len() == 1).then(|| candidates.iter().next().unwrap().clone());
            }
            queue.extend(bases_of.get(&current).into_iter().flatten().cloned());
        }
        None
    };
    let mut existing = edges
        .iter()
        .filter(|e| rs(*e, "relation") == "calls")
        .map(|e| (rs(e, "source").to_string(), rs(e, "target").to_string()))
        .collect::<BTreeSet<_>>();
    let mut added: Vec<E> = vec![];
    for result in per_file {
        for call in result.raw_calls().into_iter().flatten() {
            let (qualifier, caller, callee) = (
                rs(call, "qualifier"),
                rs(call, "caller_nid"),
                rs(call, "callee"),
            );
            if qualifier.is_empty() || caller.is_empty() || callee.is_empty() {
                continue;
            }
            // The caller's own node carries the merged graph's path.
            let Some(caller_node) = node_by_id.get(caller) else {
                continue;
            };
            let source_file = s(caller_node, "source_file");
            if !is_pascal(&source_file) {
                continue;
            }
            let Some(target) = visible_type(qualifier, &source_file)
                .and_then(|ty| class_for(&ty, &source_file))
                .and_then(|class| method_for(&class, callee))
            else {
                continue;
            };
            if target == caller || !existing.insert((caller.to_string(), target.clone())) {
                continue;
            }
            let location = call
                .rec_get("source_location")
                .cloned()
                .unwrap_or(Value::Null);
            added.push(edge_record(json!({
                "source": caller, "target": target, "relation": "calls",
                "context": "global object call", "confidence": "EXTRACTED",
                "confidence_score": 1.0, "source_file": source_file,
                "source_location": location, "weight": 1.0,
            })));
        }
    }
    append_edges(edges, added);
    Ok(())
}
