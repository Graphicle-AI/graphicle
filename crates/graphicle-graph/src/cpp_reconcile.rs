// Adapted from Graphify 0.9.128 (b2d70c5c), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/resolution.py
//! Include-proven C++ declaration folds (Graphify 0.9.106: dd8a3148,
//! c7141279, 141e408e, 78f65f6c, db1271ca, cbadcd3f).
//!
//! A plain class forward declaration folds into the one definition of its
//! exact qualified name that an unconditional in-corpus `#include` chain
//! connects it to; a zero-argument member declaration and its out-of-line
//! definition fold when their owner is that one definition and their literal
//! signatures agree. Templates, nested, local, anonymous and conditional
//! declarations stay separate; a guessed include path is no proof. The files
//! that proved a fold are recorded, so an incremental update that touches
//! one of them extracts the whole group again.
use crate::build::truthy;
use crate::extractors::resolution::s;
use crate::extractors::resolution_paths::resolve_cached;
use crate::resolver_registry::Rec;
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

/// `os.path.relpath(path, base)` over two absolute paths; `None` when they
/// share no root (another Windows drive).
fn relpath(path: &Path, base: &Path) -> Option<String> {
    let path = path.components().collect::<Vec<_>>();
    let base = base.components().collect::<Vec<_>>();
    let anchored = |c: &[Component<'_>]| {
        c.iter()
            .take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect::<Vec<_>>()
    };
    if anchored(&path) != anchored(&base) {
        return None;
    }
    let common = path.iter().zip(&base).take_while(|(a, b)| a == b).count();
    let mut parts = vec!["..".to_string(); base.len() - common];
    parts.extend(
        path[common..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    Some(if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    })
}

/// `_cpp_source_key`: a file's identity relative to `root`, or its absolute
/// path when no relative path reaches it; `""` when it cannot be resolved.
/// Whether the file belongs to the permitted corpus is checked separately.
pub fn cpp_source_key(source_file: &str, root: &Path) -> String {
    if source_file.is_empty() {
        return String::new();
    }
    let Ok(path) = resolve_cached(&root.join(source_file)) else {
        return String::new();
    };
    let base = resolve_cached(root).unwrap_or_else(|_| root.to_path_buf());
    relpath(&path, &base).unwrap_or_else(|| path.to_string_lossy().replace('\\', "/"))
}

fn path_key(path: &Path, root: &Path) -> String {
    cpp_source_key(&path.to_string_lossy(), root)
}

/// `_cpp_reconciliation_paths`: `paths`, plus every permitted file of a
/// persisted fold group one of `paths` or `changed` belongs to, so the group
/// is proved again from all its files.
pub fn cpp_reconciliation_paths(
    paths: &[PathBuf],
    nodes: &[Value],
    root: &Path,
    available: Option<&[PathBuf]>,
    changed: &[PathBuf],
) -> Vec<PathBuf> {
    let groups = nodes
        .iter()
        .filter_map(|n| n["_cpp_reconcile_files"].as_array())
        .filter(|files| !files.is_empty())
        .map(|files| {
            files
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<BTreeSet<_>>()
        })
        .collect::<Vec<_>>();
    if groups.is_empty() {
        return paths.to_vec();
    }
    let mut selected = paths
        .iter()
        .chain(changed)
        .map(|p| path_key(p, root))
        .filter(|k| !k.is_empty())
        .collect::<BTreeSet<_>>();
    if !groups.iter().any(|g| !g.is_disjoint(&selected)) {
        return paths.to_vec();
    }
    let allowed = match available {
        Some(available) => available
            .iter()
            .map(|p| path_key(p, root))
            .collect::<BTreeSet<_>>(),
        None => paths
            .iter()
            .map(|p| path_key(p, root))
            .chain(
                nodes
                    .iter()
                    .map(|n| s(n, "source_file"))
                    .filter(|sf| !sf.is_empty())
                    .map(|sf| cpp_source_key(sf, root)),
            )
            .collect(),
    };
    let allowed = allowed
        .into_iter()
        .filter(|k| !k.is_empty())
        .collect::<BTreeSet<_>>();
    let mut changed_any = true;
    while changed_any {
        changed_any = false;
        for group in &groups {
            if !group.is_disjoint(&selected) {
                let additions = group
                    .intersection(&allowed)
                    .filter(|k| !selected.contains(*k))
                    .cloned()
                    .collect::<Vec<_>>();
                changed_any |= !additions.is_empty();
                selected.extend(additions);
            }
        }
    }
    let original = paths
        .iter()
        .map(|p| path_key(p, root))
        .collect::<BTreeSet<_>>();
    let mut out = paths.to_vec();
    for sf in selected.intersection(&allowed) {
        let path = root.join(sf);
        if !original.contains(sf) && crate::inputs::is_file(&path) {
            out.push(path);
        }
    }
    out
}

/// `_cpp_exact_includes`: `file -> files it includes`, from unconditional
/// in-corpus includes only.
pub fn cpp_exact_includes<'v>(
    nodes: impl IntoIterator<Item = &'v Value>,
    edges: impl IntoIterator<Item = &'v Value>,
    root: &Path,
) -> FxHashMap<String, BTreeSet<String>> {
    let nodes = nodes.into_iter().collect::<Vec<_>>();
    cpp_exact_includes_by(edges, root, || {
        nodes
            .iter()
            .map(|n| (s(n, "id"), s(n, "source_file")))
            .collect()
    })
}

/// [`cpp_exact_includes`] with the nodes given as `id -> source_file`,
/// built only when an include edge needs it.
pub fn cpp_exact_includes_by<'v, 'n>(
    edges: impl IntoIterator<Item = &'v Value>,
    root: &Path,
    sources: impl FnOnce() -> FxHashMap<&'n str, &'n str>,
) -> FxHashMap<String, BTreeSet<String>> {
    let edges = edges
        .into_iter()
        .filter(|e| {
            s(e, "relation") == "imports"
                && e.get("_cpp_include_proof").is_some_and(truthy)
                && !e
                    .get("metadata")
                    .and_then(|m| m.get("cpp_conditions"))
                    .is_some_and(truthy)
        })
        .collect::<Vec<_>>();
    let mut includes: FxHashMap<String, BTreeSet<String>> = FxHashMap::default();
    if edges.is_empty() {
        return includes;
    }
    let by_id = sources();
    for edge in edges {
        let source = cpp_source_key(s(edge, "source_file"), root);
        let target_file = match s(edge, "target_file") {
            "" => by_id.get(s(edge, "target")).copied().unwrap_or(""),
            file => file,
        };
        if !source.is_empty() && !target_file.is_empty() {
            let target = cpp_source_key(target_file, root);
            if !target.is_empty() {
                includes.entry(source).or_default().insert(target);
            }
        }
    }
    includes
}

/// `_cpp_include_path`: the breadth-first include chain from `start` to
/// `target`, both included; empty when there is none.
pub fn cpp_include_path(
    includes: &FxHashMap<String, BTreeSet<String>>,
    start: &str,
    target: &str,
) -> Vec<String> {
    if start.is_empty() || target.is_empty() {
        return vec![];
    }
    let mut pending: Vec<(String, Vec<String>)> = vec![(start.into(), vec![start.into()])];
    let mut visited = FxHashSet::from_iter([start.to_string()]);
    let mut i = 0;
    while i < pending.len() {
        let (current, path) = pending[i].clone();
        i += 1;
        if current == target {
            return path;
        }
        for following in includes.get(&current).into_iter().flatten() {
            if visited.insert(following.clone()) {
                let mut longer = path.clone();
                longer.push(following.clone());
                pending.push((following.clone(), longer));
            }
        }
    }
    vec![]
}

fn conditional(n: &Value) -> bool {
    n.get("metadata")
        .and_then(|m| m.get("cpp_conditions"))
        .is_some_and(truthy)
}

fn class_kind(n: &Value) -> &str {
    s(n, "_cpp_class_kind")
}

/// The resolution view: the fresh nodes (`Some(index)`) and the context
/// nodes no fresh node shares an id with (`None`).
fn resolution<'v>(nodes: &'v [Value], context: &'v [Value]) -> Vec<(Option<usize>, &'v Value)> {
    // A fresh sourceless stub does not hide an unchanged file's definition
    // (Graphify 0.9.128, 5c5fbe0b).
    let fresh = nodes
        .iter()
        .filter(|n| !s(n, "source_file").is_empty())
        .map(|n| s(n, "id"))
        .collect::<FxHashSet<_>>();
    nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (Some(i), n))
        .chain(
            context
                .iter()
                .filter(|n| !s(n, "id").is_empty() && !fresh.contains(s(n, "id")))
                .map(|n| (None, n)),
        )
        .collect()
}

fn remap_edges(edges: &mut [Value], remap: &FxHashMap<String, String>) {
    for edge in edges {
        for endpoint in ["source", "target"] {
            if let Some(to) = remap.get(s(edge, endpoint)) {
                edge[endpoint] = json!(to);
            }
        }
    }
}

/// `_merge_cpp_forward_classes`: fold each plain forward declaration into the
/// single definition of its exact name an include chain connects it to. The
/// definition must be one of `nodes` (the context is read-only: an affected
/// group was extracted again). Returns `forward id -> definition id`, which
/// the caller applies to the raw calls' `caller_nid`.
pub fn merge_cpp_forward_classes(
    nodes: &mut Vec<Value>,
    edges: &mut [Value],
    context_nodes: &[Value],
    context_edges: &[Value],
    root: &Path,
) -> FxHashMap<String, String> {
    let mut remap = FxHashMap::default();
    if !nodes
        .iter()
        .any(|n| matches!(class_kind(n), "forward" | "definition"))
    {
        return remap;
    }
    let view = resolution(nodes, context_nodes);
    let includes = cpp_exact_includes(
        view.iter().map(|(_, n)| *n),
        edges.iter().chain(context_edges),
        root,
    );
    let mut groups: BTreeMap<&str, Vec<(Option<usize>, &Value)>> = BTreeMap::new();
    for &(i, n) in &view {
        let qualified = s(n, "_cpp_qualified");
        if n.get("_callable_class").is_some_and(truthy) && !qualified.is_empty() {
            groups.entry(qualified).or_default().push((i, n));
        }
    }
    let mut updates = vec![];
    for group in groups.values() {
        if group
            .iter()
            .any(|(_, n)| !matches!(class_kind(n), "forward" | "definition") || conditional(n))
        {
            continue;
        }
        let definitions = group
            .iter()
            .filter(|(_, n)| class_kind(n) == "definition")
            .collect::<Vec<_>>();
        let &[&(Some(keeper_index), keeper)] = &definitions[..] else {
            continue;
        };
        let definition_file = cpp_source_key(s(keeper, "source_file"), root);
        let mut sites = vec![];
        let mut proof_files = BTreeSet::from([definition_file.clone()]);
        for (_, declaration) in group {
            if class_kind(declaration) != "forward" {
                continue;
            }
            let declaration_file = cpp_source_key(s(declaration, "source_file"), root);
            let mut path = cpp_include_path(&includes, &definition_file, &declaration_file);
            if path.is_empty() {
                path = cpp_include_path(&includes, &declaration_file, &definition_file);
            }
            if path.is_empty() {
                continue;
            }
            remap.insert(
                s(declaration, "id").to_string(),
                s(keeper, "id").to_string(),
            );
            sites.push((
                declaration_file,
                s(declaration, "source_location").to_string(),
            ));
            proof_files.extend(path);
        }
        if !sites.is_empty() {
            sites.sort();
            updates.push((keeper_index, sites, proof_files));
        }
    }
    drop(view);
    for (index, sites, proof_files) in updates {
        let keeper = &mut nodes[index];
        if !keeper["metadata"].is_object() {
            keeper["metadata"] = json!({});
        }
        keeper["metadata"]["cpp_declaration_sites"] = sites
            .into_iter()
            .map(|(file, location)| json!({"source_file": file, "source_location": location}))
            .collect();
        keeper["_cpp_reconcile_files"] = json!(proof_files);
    }
    if !remap.is_empty() {
        nodes.retain(|n| !remap.contains_key(s(n, "id")));
        remap_edges(edges, &remap);
    }
    remap
}

/// What [`merge_cpp_member_declarations`] folded, for the raw calls.
#[derive(Default)]
pub struct MemberFold {
    /// `definition id -> declaration id`.
    pub remap: FxHashMap<String, String>,
    /// `declaration id -> owning class id`.
    owners: FxHashMap<String, String>,
    /// `class id -> its method names`.
    member_names: FxHashMap<String, FxHashSet<String>>,
}

impl MemberFold {
    /// Move a raw call of a folded definition onto the declaration; a bare
    /// call of a sibling member inside it becomes a call on `this`.
    pub fn apply<R: Rec>(&self, call: &mut R) {
        for key in ["caller_nid", "evidence_owner"] {
            let to = call
                .rec_get(key)
                .and_then(Value::as_str)
                .and_then(|id| self.remap.get(id));
            if let Some(to) = to {
                let to = to.clone();
                call.rec_set_str(key, &to);
            }
        }
        let caller = call
            .rec_get("caller_nid")
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(owner) = self.owners.get(caller) else {
            return;
        };
        let callee = call.rec_get("callee").and_then(Value::as_str).unwrap_or("");
        if !call.rec_get("is_member_call").is_some_and(truthy)
            && self
                .member_names
                .get(owner)
                .is_some_and(|names| names.contains(callee))
        {
            call.rec_set("is_member_call", json!(true));
            call.rec_set_str("receiver", "this");
        }
    }
}

fn records(n: &Value) -> &[Value] {
    n["_cpp_member_records"]
        .as_array()
        .map_or(&[], Vec::as_slice)
}

/// `_merge_cpp_member_declarations`: fold a zero-argument member's
/// out-of-line definition into its declaration when one class definition
/// owns the declaration, the definition's file includes the declaration's,
/// and their literal signatures agree.
pub fn merge_cpp_member_declarations(
    nodes: &mut Vec<Value>,
    edges: &mut [Value],
    context_nodes: &[Value],
    context_edges: &[Value],
    root: &Path,
) -> MemberFold {
    let mut fold = MemberFold::default();
    if !nodes.iter().any(|n| !records(n).is_empty()) {
        return fold;
    }
    let view = resolution(nodes, context_nodes);
    let includes = cpp_exact_includes(
        view.iter().map(|(_, n)| *n),
        edges.iter().chain(context_edges),
        root,
    );
    let mut owners: FxHashMap<&str, Vec<&Value>> = FxHashMap::default();
    let mut members: BTreeMap<&str, Vec<(Option<usize>, &Value)>> = BTreeMap::new();
    for &(i, n) in &view {
        let qualified = s(n, "_cpp_qualified");
        if n.get("_callable_class").is_some_and(truthy) && !qualified.is_empty() {
            owners.entry(qualified).or_default().push(n);
        }
        for record in records(n) {
            members
                .entry(s(record, "qualified"))
                .or_default()
                .push((i, n));
        }
    }
    let owned = edges
        .iter()
        .chain(context_edges)
        .filter(|e| s(e, "relation") == "method")
        .map(|e| (s(e, "source"), s(e, "target")))
        .collect::<FxHashSet<_>>();
    let mut updates = vec![];
    for (qualified, group) in &members {
        let Some((scope, _)) = qualified.rsplit_once("::") else {
            continue;
        };
        if group.len() != 2 {
            continue;
        }
        let classes = owners.get(scope).map_or(&[][..], Vec::as_slice);
        // A plain forward declares no members, so one the forward fold left
        // apart is no rival owner (cbadcd3f); any other kind is.
        let definitions = classes
            .iter()
            .filter(|c| class_kind(c) == "definition")
            .collect::<Vec<_>>();
        if definitions.len() != 1
            || classes
                .iter()
                .any(|c| !matches!(class_kind(c), "forward" | "definition"))
        {
            continue;
        }
        let owner = *definitions[0];
        if group.iter().any(|(_, n)| {
            records(n).len() != 1 || !truthy(&records(n)[0]["signature"]) || conditional(n)
        }) {
            continue;
        }
        let of_kind = |kind: &str| {
            group
                .iter()
                .filter(|(_, n)| s(&records(n)[0], "kind") == kind)
                .collect::<Vec<_>>()
        };
        let (declarations, definitions) = (of_kind("declaration"), of_kind("definition"));
        let (&[&(Some(declaration_index), declaration)], &[&(Some(_), definition)]) =
            (&declarations[..], &definitions[..])
        else {
            continue;
        };
        if !owned.contains(&(s(owner, "id"), s(declaration, "id")))
            || records(declaration)[0]["signature"] != records(definition)[0]["signature"]
        {
            continue;
        }
        let declaration_file = cpp_source_key(s(declaration, "source_file"), root);
        let definition_file = cpp_source_key(s(definition, "source_file"), root);
        let path = cpp_include_path(&includes, &definition_file, &declaration_file);
        if path.is_empty() {
            continue;
        }
        fold.remap
            .insert(s(definition, "id").into(), s(declaration, "id").into());
        fold.owners
            .insert(s(declaration, "id").into(), s(owner, "id").into());
        let mut proof = path.into_iter().collect::<BTreeSet<_>>();
        proof.extend(
            owner["_cpp_reconcile_files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string),
        );
        // The definition's own `source_file`, not its key: the key is
        // relative to the cache root, which an out-of-tree corpus's
        // normalization cannot anchor again (78f65f6c).
        updates.push((
            declaration_index,
            s(definition, "source_file").to_string(),
            s(definition, "source_location").to_string(),
            proof,
        ));
    }
    if fold.remap.is_empty() {
        return fold;
    }
    let by_id = view
        .iter()
        .map(|(_, n)| (s(n, "id"), *n))
        .collect::<FxHashMap<_, _>>();
    for (owner, member) in &owned {
        let label = by_id.get(member).map_or("", |n| s(n, "label"));
        if let Some(name) = label.strip_prefix('.').and_then(|l| l.strip_suffix("()")) {
            fold.member_names
                .entry(owner.to_string())
                .or_default()
                .insert(name.to_string());
        }
    }
    drop(by_id);
    drop(owned);
    drop(members);
    drop(owners);
    drop(view);
    for (index, file, location, proof) in updates {
        let declaration = &mut nodes[index];
        declaration["definition_file"] = json!(file);
        declaration["definition_location"] = json!(location);
        declaration["_cpp_reconcile_files"] = json!(proof);
    }
    nodes.retain(|n| !fold.remap.contains_key(s(n, "id")));
    remap_edges(edges, &fold.remap);
    fold
}

/// The context with every node and edge of a `refreshed` file left out.
pub fn without_refreshed(
    paths: &[PathBuf],
    context_nodes: &[Value],
    context_edges: &[Value],
    root: &Path,
) -> (Vec<Value>, Vec<Value>) {
    let refreshed = paths
        .iter()
        .map(|p| path_key(p, root))
        .collect::<FxHashSet<_>>();
    let keep = |v: &&Value| !refreshed.contains(&cpp_source_key(s(v, "source_file"), root));
    (
        context_nodes.iter().filter(keep).cloned().collect(),
        context_edges.iter().filter(keep).cloned().collect(),
    )
}

/// The persisted fold groups `paths` touch, extracted whole: the expanded
/// paths and the context without their files; `None` when nothing changes.
pub fn reconcile_inputs(
    paths: &[PathBuf],
    context_nodes: &[Value],
    context_edges: &[Value],
    root: &Path,
) -> Option<(Vec<PathBuf>, Vec<Value>, Vec<Value>)> {
    if context_nodes.is_empty() {
        return None;
    }
    let expanded = cpp_reconciliation_paths(paths, context_nodes, root, None, &[]);
    if expanded.len() == paths.len() {
        return None;
    }
    let (nodes, edges) = without_refreshed(&expanded, context_nodes, context_edges, root);
    Some((expanded, nodes, edges))
}

/// Newly formed fold pairs have no persisted group yet: the unchanged files
/// whose declarations could pair with a fresh one, read from the context
/// (Graphify 0.9.106, dd8a3148, c7141279). Returns the paths to extract
/// instead, with the context reduced as [`reconcile_inputs`] does.
pub fn reconcile_additions<P: crate::extract::per_file::PerFile>(
    per: &[P],
    paths: &[PathBuf],
    context_nodes: &[Value],
    context_edges: &[Value],
    root: &Path,
) -> Option<(Vec<PathBuf>, Vec<Value>, Vec<Value>)> {
    if context_nodes.is_empty() {
        return None;
    }
    let text = |n: &P::R, key: &str| n.rec_get(key).and_then(Value::as_str).map(str::to_string);
    let mut cpp_names = FxHashSet::default();
    let mut member_files: FxHashMap<String, BTreeSet<String>> = FxHashMap::default();
    for n in per.iter().flat_map(|r| r.nodes().into_iter().flatten()) {
        let kind = n.rec_get("_cpp_class_kind").and_then(Value::as_str);
        if matches!(kind, Some("forward" | "definition")) {
            cpp_names.insert(text(n, "_cpp_qualified"));
        }
        if n.rec_get("_cpp_member_records").is_some_and(truthy) {
            member_files
                .entry(text(n, "_cpp_qualified").unwrap_or_default())
                .or_default()
                .insert(cpp_source_key(
                    &text(n, "source_file").unwrap_or_default(),
                    root,
                ));
        }
    }
    if cpp_names.is_empty() && member_files.is_empty() {
        return None;
    }
    let includes = if member_files.is_empty() {
        FxHashMap::default()
    } else {
        let fresh_edges = per
            .iter()
            .filter_map(|r| r.at("edges").as_array())
            .flatten();
        cpp_exact_includes_by(fresh_edges.chain(context_edges), root, || {
            let mut sources = FxHashMap::default();
            for n in per.iter().flat_map(|r| r.nodes().into_iter().flatten()) {
                let id = n.rec_get("id").and_then(Value::as_str).unwrap_or("");
                let sf = n
                    .rec_get("source_file")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                sources.insert(id, sf);
            }
            for n in context_nodes {
                sources.insert(s(n, "id"), s(n, "source_file"));
            }
            sources
        })
    };
    let present = paths
        .iter()
        .map(|p| path_key(p, root))
        .collect::<BTreeSet<_>>();
    let mut candidates = BTreeSet::new();
    for n in context_nodes {
        if matches!(class_kind(n), "forward" | "definition")
            && cpp_names.contains(&n["_cpp_qualified"].as_str().map(str::to_string))
        {
            candidates.insert(cpp_source_key(s(n, "source_file"), root));
        }
    }
    for n in context_nodes {
        if !n.get("_cpp_member_records").is_some_and(truthy) {
            continue;
        }
        let candidate = cpp_source_key(s(n, "source_file"), root);
        if member_files
            .get(s(n, "_cpp_qualified"))
            .into_iter()
            .flatten()
            .any(|source| {
                !cpp_include_path(&includes, source, &candidate).is_empty()
                    || !cpp_include_path(&includes, &candidate, source).is_empty()
            })
        {
            candidates.insert(candidate);
        }
    }
    let additions = candidates
        .iter()
        .filter(|sf| !sf.is_empty() && !present.contains(*sf))
        .map(|sf| root.join(sf))
        .filter(|p| crate::inputs::is_file(p))
        .collect::<Vec<_>>();
    if additions.is_empty() {
        return None;
    }
    let mut all = paths.to_vec();
    all.extend(additions);
    let expanded = cpp_reconciliation_paths(&all, context_nodes, root, None, &[]);
    let (nodes, edges) = without_refreshed(&expanded, context_nodes, context_edges, root);
    Some((expanded, nodes, edges))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relpath_walks_up_from_the_base() {
        assert_eq!(
            relpath(Path::new("/a/b/c.h"), Path::new("/a/d")).as_deref(),
            Some("../b/c.h")
        );
        assert_eq!(
            relpath(Path::new("/a"), Path::new("/a")).as_deref(),
            Some(".")
        );
    }

    #[test]
    fn include_path_is_breadth_first() {
        let mut includes = FxHashMap::default();
        includes.insert(
            "a".to_string(),
            BTreeSet::from(["b".to_string(), "c".to_string()]),
        );
        includes.insert("b".to_string(), BTreeSet::from(["d".to_string()]));
        includes.insert("c".to_string(), BTreeSet::from(["d".to_string()]));
        assert_eq!(cpp_include_path(&includes, "a", "d"), ["a", "b", "d"]);
        assert!(cpp_include_path(&includes, "d", "a").is_empty());
    }
}
