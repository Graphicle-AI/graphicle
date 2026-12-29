// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/csharp.py
//! Native translation of graphify/extractors/csharp.py.
//! This file resolves C# graph facts; the source parser remains in the extractor core.
use crate::{
    Result, html_compat, ids::make_id, python_compat::string, rcfile::effective_suffix,
    resolver_registry::Rec,
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
pub const DOTNET_SOURCE_EXTS: &[&str] = &[".cs", ".razor", ".cshtml"];
pub type TypeIndex = BTreeMap<(String, String), String>;
/// `(namespace, name)` -> `(id, source_file)` definitions, sorted.
pub type TypeCandidates = BTreeMap<(String, String), Vec<(String, String)>>;
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}
fn strip(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}
fn text_or_empty(value: &Value) -> String {
    if truthy(value) {
        string(value)
    } else {
        String::new()
    }
}
pub fn metadata(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}
/// `_is_cs_file`: a C# source by its effective suffix (a `.graphiclerc`
/// language declaration counts, #2961).
pub fn is_cs_file(value: &Value) -> bool {
    value.as_str().is_some_and(|s| effective_suffix(s) == ".cs")
}
fn is_plain_csharp_name(text: &str) -> bool {
    !text.is_empty() && !text.contains(['.', '(', ')']) && !text.chars().any(char::is_whitespace)
}
/// `bare_csharp_method_label` (Graphify 0.9.98, #4883): the `.Name()`
/// resolver form of a C# method label, from the extractor's bare `.Name()`
/// or the build's owner-qualified `Owner.Name()` display form; `None` for
/// anything else. Extraction, call resolution, interface dispatch and the
/// method-ghost index match the bare form, so labels read back from a
/// persisted graph go through here.
pub fn bare_csharp_method_label(label: &Value, source_file: &Value) -> Option<String> {
    if !is_cs_file(source_file) {
        return None;
    }
    let stem = label.as_str()?.strip_suffix("()")?;
    let (owner, name) = stem.rsplit_once('.')?;
    if !is_plain_csharp_name(name) || (!owner.is_empty() && !is_plain_csharp_name(owner)) {
        return None;
    }
    Some(format!(".{name}()"))
}
/// `bare_csharp_method_labels_in_nodes`: `nodes` with owner-qualified C#
/// method labels back in the `.Name()` form, or `None` when none changes.
pub fn bare_csharp_method_labels_in_nodes(nodes: &[Value]) -> Option<Vec<Value>> {
    let changed = |n: &Value| {
        bare_csharp_method_label(&n["label"], &n["source_file"])
            .filter(|bare| n["label"].as_str() != Some(bare.as_str()))
    };
    if !nodes.iter().any(|n| changed(n).is_some()) {
        return None;
    }
    Some(
        nodes
            .iter()
            .map(|n| match changed(n) {
                Some(bare) => {
                    let mut n = n.clone();
                    n["label"] = Value::String(bare);
                    n
                }
                None => n.clone(),
            })
            .collect(),
    )
}
/// `csharp_method_label_reassignments` (Graphify 0.9.98, #4883): the
/// `Owner.Name()` display label of each C# method with exactly one owner
/// whose label is a plain type name, from `(owner id, method id)` pairs of
/// `method` edges. Derived from the bare form, so it is idempotent.
pub fn csharp_method_label_reassignments<'a>(
    nodes: impl IntoIterator<Item = (&'a str, &'a Value)>,
    method_edges: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> std::collections::BTreeMap<String, String> {
    use std::collections::{BTreeMap, BTreeSet};
    let mut owner_label: BTreeMap<&str, &str> = BTreeMap::new();
    let mut bare: BTreeMap<&str, String> = BTreeMap::new();
    for (id, attrs) in nodes {
        let (Some(label), source_file) = (attrs["label"].as_str(), &attrs["source_file"]) else {
            continue;
        };
        if !is_cs_file(source_file) {
            continue;
        }
        if is_plain_csharp_name(label) {
            owner_label.insert(id, label);
        } else if let Some(b) = bare_csharp_method_label(&attrs["label"], source_file) {
            bare.insert(id, b);
        }
    }
    let mut owners: BTreeMap<&str, BTreeSet<Option<&str>>> = BTreeMap::new();
    for (owner, method) in method_edges {
        if bare.contains_key(method) {
            owners
                .entry(method)
                .or_default()
                .insert(owner_label.get(owner).copied());
        }
    }
    owners
        .into_iter()
        .filter_map(|(method, labels)| {
            let mut labels = labels.into_iter();
            match (labels.next(), labels.next()) {
                (Some(Some(owner)), None) => {
                    Some((method.to_string(), format!("{owner}{}", bare[method])))
                }
                _ => None,
            }
        })
        .collect()
}
pub fn is_dotnet_source_file(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| DOTNET_SOURCE_EXTS.contains(&effective_suffix(s).as_str()))
}
/// `_definition_sort_key`: duplicate definitions in a deterministic order,
/// the source path compared by segment, so `repo/...` sorts before
/// `repo-feature/...` and a referrer that nothing nearer decides for binds
/// to the canonical checkout (Graphify 0.9.131, #6152).
fn sort_key(node: &Value) -> (Vec<String>, String, String) {
    (
        text_or_empty(&node["source_file"])
            .replace('\\', "/")
            .split('/')
            .map(str::to_string)
            .collect(),
        text_or_empty(&node["source_location"]),
        text_or_empty(&node["id"]),
    )
}
/// `_build_csharp_type_def_index`. With `edges`, targets of `case_of`,
/// `defines` and `method` edges (enum members, properties, fields, methods)
/// are never type definitions, even when they share a type's name (#3815).
pub fn build_csharp_type_def_index(nodes: &[Value], edges: Option<&[Value]>) -> TypeIndex {
    type_def_index_of(nodes, edges)
}
/// `edge[key]` (`Null` when absent) on an edge of either record form.
fn edge_at<'a, E: Rec>(edge: &'a E, key: &str) -> &'a Value {
    static NULL: Value = Value::Null;
    edge.rec_get(key).unwrap_or(&NULL)
}
/// [`build_csharp_type_def_index`] over edges in either record form.
pub fn type_def_index_of<E: Rec>(nodes: &[Value], edges: Option<&[E]>) -> TypeIndex {
    type_def_candidates_of(nodes, edges)
        .into_iter()
        .map(|(key, candidates)| (key, candidates[0].0.clone()))
        .collect()
}
/// `(namespace, name)` -> every C# definition as `(id, source_file)`, in
/// [`sort_key`] order, so element 0 is the deterministic default. A scan
/// root can hold one checkout twice, a repo and its worktree
/// (`_build_csharp_type_def_candidates`, Graphify 0.9.131, #6152).
pub fn type_def_candidates_of<E: Rec>(nodes: &[Value], edges: Option<&[E]>) -> TypeCandidates {
    let non_type_ids: HashSet<&str> = edges
        .into_iter()
        .flatten()
        .filter(|e| {
            matches!(
                e.rec_get("relation").and_then(Value::as_str),
                Some("case_of" | "defines" | "method")
            )
        })
        .filter_map(|e| {
            let tgt = edge_at(e, "_tgt");
            let target = if truthy(tgt) {
                tgt
            } else {
                edge_at(e, "target")
            };
            target.as_str()
        })
        .collect();
    let mut candidates: BTreeMap<(String, String), Vec<&Value>> = BTreeMap::new();
    for node in nodes {
        if node["type"] == "namespace" {
            continue;
        }
        let meta = metadata(&node["metadata"]);
        if meta.get("is_nested_type").is_some_and(truthy) {
            continue;
        }
        let (Some(id), Some(label)) = (node["id"].as_str(), node["label"].as_str()) else {
            continue;
        };
        if id.is_empty()
            || label.is_empty()
            || non_type_ids.contains(id)
            || !is_cs_file(&node["source_file"])
            || node["file_type"] != "code"
            || label.ends_with(')')
            || label.starts_with('.')
            || label.contains('.')
        {
            continue;
        }
        let namespace = meta.get("namespace").and_then(Value::as_str).unwrap_or("");
        let key = (namespace.to_string(), label.to_string());
        candidates.entry(key).or_default().push(node);
    }
    candidates
        .into_iter()
        .map(|(key, mut found)| {
            found.sort_by_cached_key(|node| sort_key(node));
            let found = found
                .into_iter()
                .map(|node| {
                    (
                        node["id"].as_str().unwrap().to_string(),
                        text_or_empty(&node["source_file"]),
                    )
                })
                .collect();
            (key, found)
        })
        .collect()
}
/// `_pick_nearest_candidate`: among twin definitions, the one nearest
/// `referrer_file`; the sorted default when proximity names no unique
/// winner or there is nothing to compare against (Graphify 0.9.131, #6152).
pub fn pick_nearest_candidate(
    candidates: &[(String, String)],
    referrer_file: &str,
) -> Option<String> {
    let (first, _) = candidates.first()?;
    // One id under every file (a namespace several files declare) needs no
    // proximity.
    if candidates.iter().all(|(id, _)| id == first) {
        return Some(first.clone());
    }
    if candidates.len() > 1 && !referrer_file.is_empty() {
        let files: Map<String, Value> = candidates
            .iter()
            .map(|(id, file)| (id.clone(), Value::from(file.as_str())))
            .collect();
        if let Some(winner) = crate::paths::path_proximity_winner(referrer_file, &files) {
            return Some(winner);
        }
    }
    Some(first.clone())
}
pub fn strip_trailing_csharp_generic_args(value: &str) -> String {
    let value = strip(value);
    if !value.ends_with('>') {
        return value.into();
    }
    let mut depth = 0;
    for (offset, c) in value.char_indices().rev() {
        if c == '>' {
            depth += 1;
        } else if c == '<' {
            depth -= 1;
            if depth == 0 {
                return strip(&value[..offset]).into();
            }
        }
    }
    value.into()
}
fn prune_repointed(nodes: &mut Vec<Value>, edges: &[Value], repointed: &BTreeSet<String>) {
    let referenced: BTreeSet<_> = edges
        .iter()
        .flat_map(|e| [e["source"].as_str(), e["target"].as_str()])
        .flatten()
        .collect();
    nodes.retain(|node| {
        node["id"]
            .as_str()
            .is_none_or(|id| !repointed.contains(id) || referenced.contains(id))
    });
}
pub fn resolve_cross_file_csharp_imports(nodes: &mut Vec<Value>, edges: &mut [Value]) {
    let mut sorted: Vec<_> = nodes.iter().collect();
    sorted.sort_by_key(|n| sort_key(n));
    let mut namespaces = BTreeMap::new();
    let mut namespace_candidates: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for node in sorted {
        if node["type"] != "namespace" {
            continue;
        }
        if let (Some(label), Some(id)) = (
            node["label"].as_str().filter(|s| !s.is_empty()),
            node["id"].as_str().filter(|s| !s.is_empty()),
        ) {
            namespaces
                .entry(label.to_string())
                .or_insert_with(|| id.to_string());
            namespace_candidates
                .entry(label.to_string())
                .or_default()
                .push((id.to_string(), text_or_empty(&node["source_file"])));
        }
    }
    let types = type_def_candidates_of(nodes, Some(edges));
    if namespaces.is_empty() && types.is_empty() {
        return;
    }
    let file_by_id: HashMap<String, String> = nodes
        .iter()
        .filter_map(|node| {
            node["id"]
                .as_str()
                .map(|id| (id.to_string(), text_or_empty(&node["source_file"])))
        })
        .collect();
    let mut repointed = BTreeSet::new();
    for edge in edges.iter_mut() {
        if edge["relation"] != "imports" {
            continue;
        }
        let meta = metadata(&edge["metadata"]);
        let Some(target) = meta
            .get("target_fqn")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let referrer = edge["source"]
            .as_str()
            .and_then(|id| file_by_id.get(id))
            .map_or("", String::as_str);
        let resolved = match meta.get("using_kind").and_then(Value::as_str) {
            Some("namespace") => namespace_candidates
                .get(target)
                .and_then(|found| pick_nearest_candidate(found, referrer)),
            Some("alias") => {
                let base = strip_trailing_csharp_generic_args(&html_compat::unescape(target));
                base.rsplit_once('.').and_then(|(prefix, name)| {
                    namespaces
                        .contains_key(prefix)
                        .then(|| {
                            types
                                .get(&(prefix.into(), name.into()))
                                .and_then(|found| pick_nearest_candidate(found, referrer))
                        })
                        .flatten()
                })
            }
            _ => None,
        };
        if let Some(resolved) = resolved.filter(|v| edge["target"].as_str() != Some(v)) {
            if let Some(old) = edge["target"].as_str().filter(|s| !s.is_empty()) {
                repointed.insert(old.into());
            }
            edge["target"] = resolved.into();
        }
    }
    if !repointed.is_empty() {
        prune_repointed(nodes, edges, &repointed);
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Using {
    pub target: String,
    pub scope_kind: Value,
    pub scope_id: Value,
}
#[derive(Clone, Debug)]
pub struct CsharpNameResolver {
    pub node_by_id: BTreeMap<String, Value>,
    /// `(namespace, name)` -> every definition, sorted; a referrer picks the
    /// one in its own checkout (Graphify 0.9.131, #6152).
    pub type_def_candidates: TypeCandidates,
    pub known_namespaces: BTreeSet<String>,
    pub namespace_usings_by_file: BTreeMap<String, Vec<Using>>,
    pub aliases_by_file: BTreeMap<String, Vec<(String, Vec<Using>)>>,
    /// `using static Holder;` directives per file (#4235).
    pub static_usings_by_file: BTreeMap<String, Vec<Using>>,
    /// Holder type id -> nested type label -> the canonical nested type id.
    pub nested_types_by_holder: BTreeMap<String, BTreeMap<String, String>>,
    /// C# type id -> the types it inherits from, by `inherits` edges
    /// (Graphify 0.9.110, #5185).
    pub base_types_by_holder: BTreeMap<String, Vec<String>>,
    /// Every namespace a C# file declares, with its enclosing namespaces
    /// (`namespace A.B.C` declares `A` and `A.B` too; Graphify 0.9.121).
    pub declared_namespaces: BTreeSet<String>,
    /// The label of every nested type in the corpus (Graphify 0.9.121).
    pub nested_type_labels: BTreeSet<String>,
    /// Lexical nesting, for simple-name lookup in enclosing types (C# 7.6.1;
    /// Graphify 0.9.126, #5249): nested type -> the type that declares it.
    pub holder_of_type: BTreeMap<String, String>,
    /// Member (method, constructor, ...) -> its owning type, by `method` edges.
    pub owner_of_member: BTreeMap<String, String>,
}
impl CsharpNameResolver {
    pub fn new(nodes: &[Value], edges: &[Value]) -> Self {
        Self::new_of(nodes, edges)
    }
    /// [`Self::new`] over edges in either record form.
    pub fn new_of<E: Rec>(nodes: &[Value], edges: &[E]) -> Self {
        let node_by_id = nodes
            .iter()
            .filter_map(|node| {
                node["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(|id| (id.to_string(), node.clone()))
            })
            .collect();
        let type_def_candidates = type_def_candidates_of(nodes, Some(edges));
        let known_namespaces = nodes
            .iter()
            .filter(|n| n["type"] == "namespace")
            .filter_map(|n| n["label"].as_str().map(str::to_string))
            .collect();
        let mut out = Self {
            node_by_id,
            type_def_candidates,
            known_namespaces,
            namespace_usings_by_file: BTreeMap::new(),
            aliases_by_file: BTreeMap::new(),
            static_usings_by_file: BTreeMap::new(),
            nested_types_by_holder: BTreeMap::new(),
            base_types_by_holder: BTreeMap::new(),
            declared_namespaces: BTreeSet::new(),
            nested_type_labels: BTreeSet::new(),
            holder_of_type: BTreeMap::new(),
            owner_of_member: BTreeMap::new(),
        };
        for node in nodes {
            if node["type"] == "namespace"
                && let Some(label) = node["label"].as_str().filter(|l| !l.is_empty())
                && is_cs_file(&node["source_file"])
            {
                let parts = label.split('.').collect::<Vec<_>>();
                for i in 1..=parts.len() {
                    out.declared_namespaces.insert(parts[..i].join("."));
                }
            }
        }
        for edge in edges {
            if *edge_at(edge, "relation") != "imports" {
                continue;
            }
            let Some(source) = edge_at(edge, "source")
                .as_str()
                .and_then(|id| out.node_by_id.get(id))
            else {
                continue;
            };
            if !is_dotnet_source_file(&source["label"])
                || !is_dotnet_source_file(&source["source_file"])
            {
                continue;
            }
            let source_file = source["source_file"].as_str().unwrap().to_string();
            let meta = metadata(edge_at(edge, "metadata"));
            let Some(target) = meta
                .get("target_fqn")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let entry = Using {
                target: target.into(),
                scope_kind: meta
                    .get("scope_kind")
                    .filter(|v| truthy(v))
                    .cloned()
                    .unwrap_or(json!("file")),
                scope_id: meta.get("scope_id").cloned().unwrap_or(Value::Null),
            };
            let bucket = match meta.get("using_kind").and_then(Value::as_str) {
                Some("namespace") => out.namespace_usings_by_file.entry(source_file).or_default(),
                Some("static") => out.static_usings_by_file.entry(source_file).or_default(),
                Some("alias") => {
                    let Some(alias) = meta
                        .get("alias")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let names = out.aliases_by_file.entry(source_file).or_default();
                    let index = names
                        .iter()
                        .position(|(name, _)| name == alias)
                        .unwrap_or_else(|| {
                            names.push((alias.into(), vec![]));
                            names.len() - 1
                        });
                    &mut names[index].1
                }
                _ => continue,
            };
            if !bucket.contains(&entry) {
                bucket.push(entry);
            }
        }
        // Nested types per holder, from `contains` edges: the canonical one of
        // several same-labelled nested nodes is the first by (source_file,
        // source_location, id).
        let mut nested: BTreeMap<(String, String), BTreeMap<String, &Value>> = BTreeMap::new();
        let mut bases: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for edge in edges {
            if *edge_at(edge, "relation") == "inherits"
                && let (Some(holder), Some(base)) = (
                    edge_at(edge, "source").as_str(),
                    edge_at(edge, "target").as_str(),
                )
                && out
                    .node_by_id
                    .get(holder)
                    .is_some_and(|n| is_cs_file(&n["source_file"]))
            {
                bases.entry(holder.into()).or_default().push(base.into());
            }
            if *edge_at(edge, "relation") == "method" {
                if let (Some(owner), Some(member)) = (
                    edge_at(edge, "source").as_str(),
                    edge_at(edge, "target").as_str(),
                ) {
                    out.owner_of_member
                        .entry(member.into())
                        .or_insert_with(|| owner.into());
                }
                continue;
            }
            if *edge_at(edge, "relation") != "contains" {
                continue;
            }
            let Some(target) = edge_at(edge, "target").as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let Some(node) = out.node_by_id.get(target) else {
                continue;
            };
            if node["file_type"] != "code"
                || metadata(&node["metadata"]).get("is_nested_type") != Some(&Value::Bool(true))
            {
                continue;
            }
            let Some(label) = node["label"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let Some(holder) = edge_at(edge, "source").as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            nested
                .entry((holder.to_string(), label.to_string()))
                .or_default()
                .insert(target.to_string(), node);
            out.holder_of_type
                .entry(target.to_string())
                .or_insert_with(|| holder.to_string());
        }
        let mut by_holder: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for ((holder, label), nodes) in nested {
            let canonical = nodes
                .values()
                .min_by_key(|n| {
                    (
                        nested_sort_text(&n["source_file"]),
                        nested_sort_text(&n["source_location"]),
                        nested_sort_text(&n["id"]),
                    )
                })
                .and_then(|n| n["id"].as_str())
                .unwrap_or_default()
                .to_string();
            by_holder
                .entry(holder)
                .or_default()
                .insert(label, canonical);
        }
        out.nested_type_labels = by_holder
            .values()
            .flat_map(|nested| nested.keys().cloned())
            .collect();
        out.nested_types_by_holder = by_holder;
        out.base_types_by_holder = bases;
        out
    }
    /// `resolve_receiver_type_path` (Graphify 0.9.121, #5473): the one type
    /// a dotted call receiver names (`["Audio", "Mixer"]`), else None. The
    /// caller has ruled out a value named like the head. A head that is a
    /// type or alias in scope makes the rest a nested-type or alias path;
    /// otherwise the head is a namespace, looked up in each enclosing
    /// namespace of the caller from the innermost outwards, and the first
    /// level declaring it binds. A head that is both a type and a namespace
    /// here, or that any nested type in the corpus is named like, is left
    /// unresolved.
    pub fn resolve_receiver_type_path(
        &self,
        segments: &[String],
        node: &Value,
        file: &str,
    ) -> Option<String> {
        if segments.len() < 2 || segments.iter().any(String::is_empty) {
            return None;
        }
        let head = &segments[0];
        if self.nested_type_labels.contains(head) {
            return None;
        }
        let namespace = Self::namespace(node);
        let parts = namespace
            .split('.')
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>();
        let mut head_is_namespace = false;
        let mut namespace_type = None;
        for i in (0..=parts.len()).rev() {
            let mut candidate = parts[..i].iter().map(|p| p.to_string()).collect::<Vec<_>>();
            candidate.push(head.clone());
            if self.declared_namespaces.contains(&candidate.join(".")) {
                head_is_namespace = true;
                let mut full = parts[..i].iter().map(|p| p.to_string()).collect::<Vec<_>>();
                full.extend(segments.iter().cloned());
                namespace_type = self.resolve_holder(&full.join("."), file);
                break;
            }
        }
        let (head_type, decisive) = self.resolve_type_name(head, node, file);
        if head_type.is_some() || decisive {
            if head_is_namespace {
                return None;
            }
            return self.resolve_type_name(&segments.join("."), node, file).0;
        }
        if !head_is_namespace {
            return None;
        }
        namespace_type
    }
    /// `static_using_holders`: type ids of the `using static` directives in
    /// scope at `node`.
    pub fn static_using_holders(&self, node: &Value, file: &str) -> Vec<String> {
        let mut holders: Vec<String> = vec![];
        for entry in self.static_usings_by_file.get(file).into_iter().flatten() {
            if Self::using_in_scope(&entry.scope_kind, &entry.scope_id, node)
                && let Some(holder) = self.resolve_holder(&entry.target, file)
                && !holders.contains(&holder)
            {
                holders.push(holder);
            }
        }
        holders
    }
    /// `_resolve_nested_type`: the type `name` nested in `holder`, or in a
    /// type it inherits from; unique, and only while every type walked is C#
    /// in the corpus (Graphify 0.9.110, #5185).
    pub fn resolve_nested_type(&self, holder: &str, name: &str) -> Option<String> {
        let mut hits = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut frontier = vec![holder.to_string()];
        while let Some(id) = frontier.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let node = self.node_by_id.get(&id)?;
            if !is_cs_file(&node["source_file"]) {
                return None;
            }
            if let Some(declared) = self
                .nested_types_by_holder
                .get(&id)
                .and_then(|types| types.get(name))
            {
                hits.insert(declared.clone());
                continue;
            }
            frontier.extend(
                self.base_types_by_holder
                    .get(&id)
                    .into_iter()
                    .flatten()
                    .cloned(),
            );
        }
        (hits.len() == 1).then(|| hits.into_iter().next().unwrap())
    }
    /// `_enclosing_type_chain` (Graphify 0.9.126, #5249): the types lexically
    /// enclosing `node`, innermost first. For a member the chain starts at
    /// its owning type, for a type at the type itself.
    fn enclosing_type_chain(&self, node: &Value) -> Vec<String> {
        let Some(id) = node["id"].as_str() else {
            return vec![];
        };
        let mut current = self
            .owner_of_member
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.to_string());
        let mut chain = vec![current.clone()];
        let mut seen = BTreeSet::from([current.clone()]);
        while let Some(holder) = self.holder_of_type.get(&current) {
            if !seen.insert(holder.clone()) {
                break;
            }
            chain.push(holder.clone());
            current = holder.clone();
        }
        chain
    }
    /// `_nested_type_hits`: nested types called `name` declared on `holder`
    /// or inherited from its bases. None when the base walk reaches a type
    /// outside the corpus (the name may be declared there).
    fn nested_type_hits(&self, holder: &str, name: &str) -> Option<BTreeSet<String>> {
        let mut hits = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut frontier = vec![holder.to_string()];
        while let Some(id) = frontier.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let node = self.node_by_id.get(&id)?;
            if !is_cs_file(&node["source_file"]) {
                return None;
            }
            if let Some(declared) = self
                .nested_types_by_holder
                .get(&id)
                .and_then(|types| types.get(name))
            {
                hits.insert(declared.clone());
                continue;
            }
            frontier.extend(
                self.base_types_by_holder
                    .get(&id)
                    .into_iter()
                    .flatten()
                    .cloned(),
            );
        }
        Some(hits)
    }
    /// `_resolve_in_enclosing_types`: a simple type name looked up in the
    /// nested types of each enclosing type (and what it inherits), innermost
    /// first, before any namespace. A level whose base chain leaves the
    /// corpus is skipped. Same verdict shape as [`Self::resolve_type_name`].
    fn resolve_in_enclosing_types(&self, label: &str, node: &Value) -> (Option<String>, bool) {
        for holder in self.enclosing_type_chain(node) {
            let Some(hits) = self.nested_type_hits(&holder, label) else {
                continue;
            };
            if hits.len() == 1 {
                return (hits.into_iter().next(), true);
            }
            if !hits.is_empty() {
                return (None, true);
            }
        }
        (None, false)
    }
    /// `_lookup_type`: the type id for `(namespace, name)`, preferring the
    /// copy in the referrer's own checkout (Graphify 0.9.131, #6152).
    pub fn lookup_type(&self, namespace: &str, name: &str, file: &str) -> Option<String> {
        self.type_def_candidates
            .get(&(namespace.to_string(), name.to_string()))
            .filter(|found| !found.is_empty())
            .and_then(|found| pick_nearest_candidate(found, file))
    }
    /// `_resolve_holder_nid`: the type a `using static` target names, a
    /// top-level type or a type nested (at any depth) in one, as seen from
    /// `file`.
    pub fn resolve_holder(&self, target: &str, file: &str) -> Option<String> {
        let base = strip(&strip_trailing_csharp_generic_args(&html_compat::unescape(
            target,
        )))
        .to_string();
        // One call per part of a dotted name, which a directive can spell as
        // long as it likes; no name has as many parts as a tree has levels.
        if base.is_empty() || base.matches('.').count() > super::base::MAX_TREE_DEPTH {
            return None;
        }
        let Some((prefix, name)) = base.rsplit_once('.') else {
            return self.lookup_type("", &base, file);
        };
        if let Some(hit) = self.lookup_type(prefix, name, file) {
            return Some(hit);
        }
        let parent = self.resolve_holder(prefix, file)?;
        self.resolve_nested_type(&parent, name)
    }
    pub fn namespace(node: &Value) -> String {
        metadata(&node["metadata"])
            .get("namespace")
            .and_then(Value::as_str)
            .unwrap_or("")
            .into()
    }
    pub fn scope_chain(node: &Value) -> Vec<Value> {
        metadata(&node["metadata"])
            .get("scope_chain")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }
    pub fn using_in_scope(kind: &Value, id: &Value, node: &Value) -> bool {
        kind == "file" || (!id.is_null() && Self::scope_chain(node).contains(id))
    }
    pub fn scopes_for(&self, node: &Value, file: &str) -> Vec<String> {
        let mut scopes = vec![Self::namespace(node)];
        if !scopes.contains(&String::new()) {
            scopes.push(String::new());
        }
        for entry in self
            .namespace_usings_by_file
            .get(file)
            .into_iter()
            .flatten()
        {
            if Self::using_in_scope(&entry.scope_kind, &entry.scope_id, node)
                && !scopes.contains(&entry.target)
            {
                scopes.push(entry.target.clone());
            }
        }
        scopes
    }
    /// `visible_namespaces` (Graphify 0.9.105, #4828): the namespaces visible
    /// to extension-method lookup, innermost level first. For each enclosing
    /// namespace declaration, innermost first and ending with the compilation
    /// unit, that namespace and the `using` directives declared at that
    /// level. A file-level using belongs to the compilation unit, so it is
    /// considered only at the outermost level; a namespace-scoped using is
    /// visible at every level inside it.
    pub fn visible_namespaces(&self, node: &Value, file: &str) -> Vec<BTreeSet<String>> {
        let namespace = Self::namespace(node);
        let chain = namespace
            .split('.')
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>();
        let usings = self
            .namespace_usings_by_file
            .get(file)
            .map(Vec::as_slice)
            .unwrap_or_default();
        (0..=chain.len())
            .rev()
            .map(|i| {
                let mut visible = BTreeSet::from([chain[..i].join(".")]);
                for entry in usings {
                    if entry.scope_kind == "file" {
                        if i == 0 {
                            visible.insert(entry.target.clone());
                        }
                    } else if Self::using_in_scope(&entry.scope_kind, &entry.scope_id, node) {
                        visible.insert(entry.target.clone());
                    }
                }
                visible
            })
            .collect()
    }
    /// Whether `file` has a `using` alias named `label`.
    pub fn has_alias(&self, file: &str, label: &str) -> bool {
        self.aliases(file, label).is_some()
    }
    fn aliases(&self, file: &str, label: &str) -> Option<&Vec<Using>> {
        self.aliases_by_file
            .get(file)?
            .iter()
            .find(|(name, _)| name == label)
            .map(|(_, v)| v)
    }
    pub fn resolve_alias(&self, label: &str, node: &Value, file: &str) -> Option<String> {
        let mut hits = BTreeSet::new();
        for entry in self.aliases(file, label).into_iter().flatten() {
            if !Self::using_in_scope(&entry.scope_kind, &entry.scope_id, node) {
                continue;
            }
            let base = strip_trailing_csharp_generic_args(&html_compat::unescape(&entry.target));
            // Preserve the pinned rpartition behavior for an unqualified alias.
            let (namespace, name) = base.rsplit_once('.').unwrap_or(("", ""));
            if name.is_empty() {
                continue;
            }
            if let Some(hit) = self.lookup_type(namespace, name, file) {
                hits.insert(hit);
            }
        }
        (hits.len() == 1).then(|| hits.into_iter().next().unwrap())
    }
    pub fn resolve_type_name(
        &self,
        label: &str,
        node: &Value,
        file: &str,
    ) -> (Option<String>, bool) {
        // `global::A.B` names a type from the root; `Outer.Inner` walks the
        // nested types of what `Outer` names (Graphify 0.9.110, #5185).
        if let Some(rest) = label.strip_prefix("global::") {
            return (self.resolve_holder(rest, file), true);
        }
        if let Some((first, rest)) = label.split_once('.') {
            let (holder, decisive) = self.resolve_type_name(first, node, file);
            if let Some(mut holder) = holder {
                for segment in rest.split('.') {
                    match self.resolve_nested_type(&holder, segment) {
                        Some(next) => holder = next,
                        None => return (None, true),
                    }
                }
                return (Some(holder), true);
            }
            if decisive && self.aliases(file, first).is_none() {
                return (None, true);
            }
            let (qualifier, name) = label.rsplit_once('.').unwrap_or(("", label));
            if let Some(qualified) = self.resolve_qualified(name, &json!(qualifier), node, file) {
                return (Some(qualified), true);
            }
            return (
                if decisive {
                    None
                } else {
                    self.resolve_holder(label, file)
                },
                true,
            );
        }
        // Enclosing types come before anything a namespace declaration
        // brings in, `using` aliases included (Graphify 0.9.126, #5249).
        let (enclosing_hit, enclosing_decisive) = self.resolve_in_enclosing_types(label, node);
        if enclosing_decisive {
            return (enclosing_hit, true);
        }
        if self.aliases(file, label).is_some() {
            return (self.resolve_alias(label, node, file), true);
        }
        let mut candidates = BTreeSet::new();
        for namespace in self.scopes_for(node, file) {
            if let Some(hit) = self.lookup_type(&namespace, label, file) {
                candidates.insert(hit);
            }
        }
        // `using static Holder;` brings Holder's nested types into scope (#4235).
        for entry in self.static_usings_by_file.get(file).into_iter().flatten() {
            if Self::using_in_scope(&entry.scope_kind, &entry.scope_id, node)
                && let Some(holder) = self.resolve_holder(&entry.target, file)
                && let Some(hit) = self
                    .nested_types_by_holder
                    .get(&holder)
                    .and_then(|types| types.get(label))
            {
                candidates.insert(hit.clone());
            }
        }
        if !candidates.is_empty() {
            return (
                (candidates.len() == 1).then(|| candidates.into_iter().next().unwrap()),
                true,
            );
        }
        // A type declared in an enclosing namespace is visible from a nested
        // one, innermost first (#4204).
        let namespace = Self::namespace(node);
        let parts = namespace.split('.').collect::<Vec<_>>();
        if parts.len() > 1 {
            for i in (1..parts.len()).rev() {
                if let Some(hit) = self.lookup_type(&parts[..i].join("."), label, file) {
                    return (Some(hit), true);
                }
            }
        }
        (None, false)
    }
    pub fn resolve_label(&self, label: &str, node: &Value, file: &str) -> Option<String> {
        self.resolve_type_name(label, node, file).0
    }
    pub fn resolve_qualified(
        &self,
        label: &str,
        qualifier: &Value,
        node: &Value,
        file: &str,
    ) -> Option<String> {
        let qualifier = qualifier.as_str().filter(|s| !s.is_empty())?;
        let in_scope: Vec<_> = self
            .aliases(file, qualifier)
            .into_iter()
            .flatten()
            .filter(|entry| Self::using_in_scope(&entry.scope_kind, &entry.scope_id, node))
            .collect();
        if !in_scope.is_empty() {
            let hits: BTreeSet<_> = in_scope
                .into_iter()
                .filter_map(|entry| {
                    let namespace =
                        strip_trailing_csharp_generic_args(&html_compat::unescape(&entry.target));
                    self.lookup_type(&namespace, label, file)
                })
                .collect();
            return (hits.len() == 1).then(|| hits.into_iter().next().unwrap());
        }
        if self.known_namespaces.contains(qualifier) {
            self.lookup_type(qualifier, label, file)
        } else {
            None
        }
    }
}
/// `str(n.get(key) or "")`, the sort text of the canonical nested type.
fn nested_sort_text(value: &Value) -> String {
    if truthy(value) {
        string(value)
    } else {
        String::new()
    }
}
fn placeholder(node: &Value) -> bool {
    truthy(node) && !truthy(&node["source_file"])
}
fn label_for_target(target: &Value, file: &str, resolver: &CsharpNameResolver) -> Option<String> {
    let label = target["label"].as_str().filter(|s| !s.is_empty())?;
    let Some(stem) = label.strip_suffix(".cs") else {
        return Some(label.into());
    };
    for (alias, _) in resolver.aliases_by_file.get(file).into_iter().flatten() {
        if alias.to_lowercase() == stem.to_lowercase() || make_id([alias]) == make_id([stem]) {
            return Some(alias.clone());
        }
    }
    (!stem.is_empty()).then(|| stem.into())
}
/// `_dangling_stub_id`: one canonical sourceless placeholder per undeclared
/// type name, shared by every file that references it (#4247). A placeholder
/// already keyed by the bare name is reused; a real or differently labelled
/// node there is never shadowed.
fn dangling_stub(
    label: &str,
    nodes: &mut Vec<Value>,
    resolver: &mut CsharpNameResolver,
    canonical: &mut BTreeMap<String, String>,
) -> String {
    if let Some(id) = canonical.get(label) {
        return id.clone();
    }
    let matches = |id: &str, resolver: &CsharpNameResolver| {
        resolver
            .node_by_id
            .get(id)
            .is_some_and(|n| placeholder(n) && n["label"] == label)
    };
    let mut id = make_id([label]);
    if resolver.node_by_id.contains_key(&id) && !matches(&id, resolver) {
        id = make_id(["csharp_type_ref", label]);
        let mut suffix = 2;
        while resolver.node_by_id.contains_key(&id) && !matches(&id, resolver) {
            id = make_id(["csharp_type_ref", label, &suffix.to_string()]);
            suffix += 1;
        }
    }
    if !resolver.node_by_id.contains_key(&id) {
        let node =
            json!({"id":id,"label":label,"file_type":"code","source_file":"","source_location":""});
        nodes.push(node.clone());
        resolver.node_by_id.insert(id.clone(), node);
    }
    canonical.insert(label.to_string(), id.clone());
    id
}
pub fn resolve_csharp_type_references(nodes: &mut Vec<Value>, edges: &mut [Value]) -> Result<()> {
    let mut resolver = CsharpNameResolver::new(nodes, edges);
    let mut repointed = BTreeSet::new();
    let mut canonical = BTreeMap::new();
    for edge in edges.iter_mut() {
        if !matches!(
            edge["relation"].as_str(),
            Some("implements" | "inherits" | "references")
        ) || !is_dotnet_source_file(&edge["source_file"])
        {
            continue;
        }
        let file = edge["source_file"].as_str().unwrap().to_string();
        let Some(source) = edge["source"]
            .as_str()
            .and_then(|id| resolver.node_by_id.get(id))
            .cloned()
        else {
            continue;
        };
        let Some(target) = edge["target"]
            .as_str()
            .and_then(|id| resolver.node_by_id.get(id))
            .cloned()
        else {
            continue;
        };
        if target["type"] != "namespace"
            && truthy(&target["source_file"])
            && !is_cs_file(&target["source_file"])
        {
            continue;
        }
        let meta = metadata(&edge["metadata"]);
        let label = if let Some(value) = meta.get("ref_token").filter(|v| truthy(v)) {
            Some(
                value
                    .as_str()
                    .ok_or("C# reference token must be a string")?
                    .to_string(),
            )
        } else {
            label_for_target(&target, &file, &resolver)
        };
        let Some(label) = label.filter(|s| !s.is_empty()) else {
            continue;
        };
        let resolved = if meta.get("qualified").is_some_and(truthy) {
            resolver.resolve_qualified(
                &label,
                meta.get("ref_qualifier").unwrap_or(&Value::Null),
                &source,
                &file,
            )
        } else {
            resolver.resolve_label(&label, &source, &file)
        };
        let previous = edge["target"].clone();
        let desired =
            resolved.unwrap_or_else(|| dangling_stub(&label, nodes, &mut resolver, &mut canonical));
        if previous.as_str() != Some(&desired) {
            edge["target"] = desired.into();
            if placeholder(&target)
                && let Some(id) = previous.as_str()
            {
                repointed.insert(id.into());
            }
        }
    }
    if !repointed.is_empty() {
        prune_repointed(nodes, edges, &repointed);
    }
    Ok(())
}
pub fn dispatch(request: &Value) -> Result<Value> {
    let operation = request["operation"].as_str().unwrap_or("");
    if operation == "csharp.unescape" {
        return Ok(json!(html_compat::unescape(
            request["text"].as_str().ok_or("Expected text")?
        )));
    }
    if operation == "csharp.strip_generic" {
        return Ok(json!(strip_trailing_csharp_generic_args(
            request["text"].as_str().ok_or("Expected type name")?
        )));
    }
    if operation == "csharp.is_cs" {
        return Ok(json!(is_cs_file(&request["value"])));
    }
    if operation == "csharp.is_dotnet" {
        return Ok(json!(is_dotnet_source_file(&request["value"])));
    }
    if operation == "csharp.metadata" {
        return Ok(json!(metadata(&request["value"])));
    }
    let mut nodes = request["nodes"].as_array().ok_or("Expected nodes")?.clone();
    let mut edges = request["edges"].as_array().cloned().unwrap_or_default();
    if operation == "csharp.index" {
        return Ok(json!(
            build_csharp_type_def_index(&nodes, request["edges"].as_array().map(Vec::as_slice))
                .into_iter()
                .collect::<Vec<_>>()
        ));
    }
    if operation == "csharp.imports" {
        resolve_cross_file_csharp_imports(&mut nodes, &mut edges);
        return Ok(json!({"nodes":nodes,"edges":edges}));
    }
    if operation == "csharp.references" {
        resolve_csharp_type_references(&mut nodes, &mut edges)?;
        return Ok(json!({"nodes":nodes,"edges":edges}));
    }
    let resolver = CsharpNameResolver::new(&nodes, &edges);
    let node = &request["source_node"];
    let label = request["label"].as_str().unwrap_or("");
    let file = request["source_file"].as_str().unwrap_or("");
    match operation {
        "csharp.resolve_type" => Ok(json!(resolver.resolve_type_name(label, node, file))),
        "csharp.resolve_label" => Ok(json!(resolver.resolve_label(label, node, file))),
        "csharp.resolve_alias" => Ok(json!(resolver.resolve_alias(label, node, file))),
        "csharp.resolve_qualified" => Ok(json!(resolver.resolve_qualified(
            label,
            &request["qualifier"],
            node,
            file
        ))),
        "csharp.scopes" => Ok(json!(resolver.scopes_for(node, file))),
        "csharp.scope_chain" => Ok(json!(CsharpNameResolver::scope_chain(node))),
        "csharp.namespace" => Ok(json!(CsharpNameResolver::namespace(node))),
        "csharp.using_in_scope" => Ok(json!(CsharpNameResolver::using_in_scope(
            &request["kind"],
            &request["id"],
            node
        ))),
        _ => Err("Unknown C# resolution operation".into()),
    }
}
