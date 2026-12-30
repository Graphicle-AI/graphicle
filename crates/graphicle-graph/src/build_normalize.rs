// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/build.py
//! Schema recovery, portable source identities, and legacy graph identifiers.
use crate::{
    Result, dedup, dedup_strings,
    extractors::{
        base,
        resolution::{field, map_field},
    },
    fsutil, ids, paths,
    python_compat::{self, scalar_key},
    record::Record,
    stored_paths,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
};
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::Number(v) => v.as_f64() != Some(0.0),
        Value::String(v) => !v.is_empty(),
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
    }
}
pub fn is_ast_tier(item: &Value) -> bool {
    if let Some(origin) = field(item, "_origin").filter(|v| !v.is_null()) {
        return origin == "ast";
    }
    field(item, "source_location")
        .and_then(Value::as_str)
        .is_some_and(|s| {
            s.strip_prefix('L')
                .and_then(|s| s.chars().next())
                .is_some_and(dedup_strings::decimal)
        })
}
/// `_is_external_stub` (0.9.80): a node minted for an import of an external
/// module. It is derived from the import edges that point at it and minted
/// again on every write, so it belongs to no extraction tier.
pub fn is_external_stub(item: &Value) -> bool {
    field(item, "external") == Some(&Value::Bool(true))
        && field(item, "type").and_then(Value::as_str) == Some("external")
        && !field(item, "source_file").is_some_and(truthy)
}
/// `_backfill_origin` (0.9.80, #2334): stamp a loaded legacy item's tier via
/// the [`is_ast_tier`] shape fallback. An external stub is never stamped and
/// loses a stamp an earlier run gave it: read as `semantic` it outlived its
/// last import edge.
pub fn backfill_origin(item: &mut Value) {
    if !item.is_object() {
        return;
    }
    if is_external_stub(item) {
        if let Some(object) = item.as_object_mut() {
            object.shift_remove("_origin");
        }
        return;
    }
    if item.get("_origin").is_none() {
        let origin = if is_ast_tier(item) { "ast" } else { "semantic" };
        item["_origin"] = json!(origin);
    }
}
/// `_execution_wins` (0.9.80, #3159): two import edges of one file pair that
/// collapse to one stay `type_only` only if both are; otherwise the marker of
/// one side would stand for a runtime import on the other and hide its cycle.
pub fn execution_wins(a: &mut Value, b: &mut Value) {
    if field(a, "type_only").is_some_and(truthy) != field(b, "type_only").is_some_and(truthy) {
        for edge in [a, b] {
            if let Some(object) = edge.as_object_mut() {
                object.shift_remove("type_only");
            }
        }
    }
}
/// `_lost_saved_semantic_nodes` (0.9.87/0.9.88, #4115/#2229/#4389): saved
/// semantic nodes whose ids are absent from the new graph. A remapped legacy
/// id (stem rewrite, `_doc` twin fold) is the same node, an external stub is
/// rebuilt from this run's import edges, a node of a `deleted_sources` file
/// may go, and a semantic ghost folded into its AST twin at the same
/// `(source_file, label)` survives as that twin.
/// `_has_independent_semantic_evidence` (Graphify 0.9.101, #4896): a
/// semantic record with provenance of its own (rationale, source URL,
/// author, contributor) is not label-folded into an AST twin. `metadata` and
/// `captured_at` ride on ordinary mention ghosts, so they do not count.
pub fn has_independent_semantic_evidence(node: &(impl crate::record::Properties + ?Sized)) -> bool {
    ["rationale", "source_url", "author", "contributor"]
        .iter()
        .any(|field| match node.get(field) {
            None | Some(Value::Null) => false,
            Some(Value::String(s)) => !s.is_empty(),
            Some(Value::Array(a)) => !a.is_empty(),
            Some(Value::Object(o)) => !o.is_empty(),
            Some(_) => true,
        })
}
/// `_dedup_shrink_allowance` (Graphify 0.9.101, #4940): how many fewer nodes
/// the graph may have because dedup merged saved ids. Merging N saved ids
/// into one survivor removes N - 1 nodes when the survivor is new this run
/// and N when it is itself a saved id; a merge whose survivor is not in the
/// new graph is a loss.
pub fn dedup_shrink_allowance(
    saved_ids: &HashSet<String>,
    new_ids: &HashSet<String>,
    dedup_remap: &std::collections::BTreeMap<String, String>,
) -> usize {
    let mut losers_by_survivor: std::collections::BTreeMap<&str, usize> = Default::default();
    for (loser, survivor) in dedup_remap {
        if saved_ids.contains(loser) && new_ids.contains(survivor) {
            *losers_by_survivor.entry(survivor).or_default() += 1;
        }
    }
    losers_by_survivor
        .into_iter()
        .map(|(survivor, count)| {
            if saved_ids.contains(survivor) {
                count
            } else {
                count - 1
            }
        })
        .sum()
}
pub fn lost_saved_semantic_nodes(
    saved_nodes: &[Value],
    new_nodes: &[Value],
    deleted_sources: &[String],
) -> Vec<Value> {
    lost_saved_semantic_nodes_with(saved_nodes, new_nodes, deleted_sources, None, None)
}
/// [`lost_saved_semantic_nodes`] that also fills `folded` with each saved id
/// a fold of the build merged into an AST twin (`{saved id: twin id}`,
/// Graphify 0.9.97, #4778) and excuses a saved id `dedup_remap` folded into
/// a survivor present in the new graph (0.9.101, #4940). Label-only folds
/// apply only to evidence-free mentions of another file, as in the build
/// (0.9.101, #4896).
pub fn lost_saved_semantic_nodes_with(
    saved_nodes: &[Value],
    new_nodes: &[Value],
    deleted_sources: &[String],
    mut folded: Option<&mut std::collections::BTreeMap<String, String>>,
    dedup_remap: Option<&std::collections::BTreeMap<String, String>>,
) -> Vec<Value> {
    let norm = |source: &str| source.replace('\\', "/");
    let deleted: HashSet<String> = deleted_sources
        .iter()
        .filter(|source| !source.is_empty())
        .map(|source| norm(source))
        .collect();
    let new_ids: BTreeSet<python_compat::ScalarKey> = new_nodes
        .iter()
        .filter(|node| node.is_object())
        .filter_map(|node| scalar_key(field(node, "id").unwrap_or(&Value::Null)))
        .collect();
    let label_of = |node: &Value| {
        field(node, "label")
            .map(python_compat::string)
            .unwrap_or_default()
            .trim_matches(dedup_strings::whitespace)
            .to_owned()
    };
    let mut ast_locations: std::collections::HashMap<(String, String), String> = Default::default();
    let mut ast_collisions = HashSet::new();
    // AST file nodes, for the label-only fold of the build (#3344).
    let mut ast_files: Vec<(String, String)> = Vec::new();
    let id_text = |node: &Value| python_compat::string(field(node, "id").unwrap_or(&Value::Null));
    for node in new_nodes {
        if !node.is_object() || field(node, "_origin").is_none_or(|origin| origin != "ast") {
            continue;
        }
        let Some(source) = field(node, "source_file")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let label = label_of(node);
        if label.is_empty() {
            continue;
        }
        if crate::build_labels::is_file_node_label_str(&label, source) {
            ast_files.push((id_text(node), source.to_owned()));
        }
        let key = (norm(source), label);
        if ast_locations.insert(key.clone(), id_text(node)).is_some() {
            ast_collisions.insert(key);
        }
    }
    let stem_remap = semantic_id_remap(saved_nodes, None);
    let rewritten: Vec<Value> = saved_nodes
        .iter()
        .map(
            |node| match node["id"].as_str().and_then(|id| stem_remap.get(id)) {
                Some(new) if node.is_object() => {
                    let mut node = node.clone();
                    node["id"] = json!(new);
                    node
                }
                _ => node.clone(),
            },
        )
        .collect();
    let doc_remap = doc_twin_remap(&rewritten);
    let renamed_present = |id: &str| {
        let renamed = stem_remap.get(id).map_or(id, String::as_str);
        let renamed = doc_remap.get(renamed).map_or(renamed, String::as_str);
        new_ids.contains(&python_compat::ScalarKey::Text(renamed.to_owned()))
    };
    let mut lost = Vec::new();
    for node in saved_nodes {
        if !node.is_object() || is_ast_tier(node) {
            continue;
        }
        if field(node, "external") == Some(&Value::Bool(true))
            || field(node, "type").and_then(Value::as_str) == Some("external")
        {
            continue;
        }
        let id = field(node, "id").unwrap_or(&Value::Null);
        if scalar_key(id).is_some_and(|key| new_ids.contains(&key)) {
            continue;
        }
        if id.as_str().is_some_and(renamed_present) {
            continue;
        }
        if let Some(remap) = dedup_remap
            && let Some(survivor) = id.as_str().and_then(|id| remap.get(id))
            && renamed_present(survivor)
        {
            continue;
        }
        let raw_source = field(node, "source_file")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let source = raw_source.map(norm);
        let label = label_of(node);
        let evidence = node
            .as_object()
            .is_some_and(has_independent_semantic_evidence);
        let id_string = python_compat::string(id);
        if let Some(source) = &source
            && !label.is_empty()
        {
            let key = (source.clone(), label.clone());
            if !evidence
                && !ast_collisions.contains(&key)
                && let Some(twin) = ast_locations.get(&key)
            {
                if let Some(folded) = folded.as_deref_mut() {
                    folded.insert(id_string.clone(), twin.clone());
                }
                continue;
            }
            // A full rebuild can relabel an AST file node with a
            // path-qualified suffix when several files share a basename;
            // an evidence-free mention of the same file then matches by
            // exact source identity (Graphify 0.9.101).
            if !evidence {
                let same_source: BTreeSet<&String> = ast_files
                    .iter()
                    .filter(|(_, sf)| {
                        norm(sf) == *source
                            && crate::build_labels::is_file_node_label_str(&label, sf)
                    })
                    .map(|(twin, _)| twin)
                    .collect();
                if same_source.len() == 1 {
                    if let Some(folded) = folded.as_deref_mut() {
                        folded.insert(
                            id_string.clone(),
                            (*same_source.iter().next().unwrap()).clone(),
                        );
                    }
                    continue;
                }
            }
        }
        // Only an evidence-free mention of another file folds by label into
        // the one AST file node it names (#3344, #4778, #4896).
        if !label.is_empty()
            && !evidence
            && !raw_source.is_some_and(|sf| crate::build_labels::is_file_node_label_str(&label, sf))
        {
            let twins: Vec<&String> = ast_files
                .iter()
                .filter(|(_, sf)| crate::build_labels::is_file_node_label_str(&label, sf))
                .map(|(twin, _)| twin)
                .collect();
            if twins.len() == 1 {
                if let Some(folded) = folded.as_deref_mut() {
                    folded.insert(id_string.clone(), twins[0].clone());
                }
                continue;
            }
        }
        if source
            .as_ref()
            .is_some_and(|source| deleted.contains(source))
        {
            continue;
        }
        lost.push(node.clone());
    }
    lost
}
/// Fold legacy node field aliases onto canonical keys (#2194, 0.9.88 #4391):
/// `name` -> `label`, and the first non-blank of `file`, `path`, `filepath`
/// -> `source_file`. A canonical field that already holds a value wins. A
/// node's `confidence`/`confidence_score` pair folds like an edge's
/// (Graphify 0.9.93, #4529); a node with neither is left untouched.
pub fn fold_node_aliases(node: &mut Value) {
    let Some(n) = node.as_object_mut() else {
        return;
    };
    if !map_field(n, "label").is_some_and(truthy)
        && map_field(n, "name")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    {
        let value = n.shift_remove("name").unwrap();
        n.insert("label".into(), value);
    }
    if !map_field(n, "source_file").is_some_and(truthy) {
        for alias in ["file", "path", "filepath"] {
            if map_field(n, alias)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim_matches(dedup_strings::whitespace).is_empty())
            {
                let value = n.shift_remove(alias).unwrap();
                n.insert("source_file".into(), value);
                break;
            }
        }
    }
    fold_confidence(n);
}
pub fn fold_edge_aliases(edge: &mut Value) {
    if let Some(e) = edge.as_object_mut() {
        fold_edge_record_aliases(e);
    }
}
/// [`fold_edge_aliases`] on an edge record of either form.
pub(crate) fn fold_edge_record_aliases<R: Record>(e: &mut R) {
    for alias in ["type", "relationship"] {
        if !e.get("relation").is_some_and(truthy)
            && e.get(alias)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        {
            let v = e.take_key(alias).unwrap();
            e.put("relation", v);
        }
    }
    fold_confidence(e);
}
/// `_fold_confidence` (Graphify 0.9.92-0.9.93, #2194, #4495, #4529): a legacy
/// or model-drifted `confidence` folds onto the enum, in place, on nodes,
/// edges and hyperedges alike.
///
/// - A number (pre-enum graphs stored the semantic pass's float) becomes
///   `INFERRED`; the float moves to `confidence_score` unless one is set.
/// - A string that is a case variant of an enum value is corrected to it.
/// - Any other string (`high`, `confirmed`) becomes `INFERRED`, and when it
///   parses as a float it backfills a missing `confidence_score`.
/// - A `confidence_score` with no `confidence` backfills `INFERRED`.
pub(crate) fn fold_confidence<R: Record>(e: &mut R) {
    let score_missing = |e: &R| e.get("confidence_score").is_none_or(Value::is_null);
    match e.get("confidence").cloned() {
        Some(Value::Number(v)) => {
            if score_missing(e) {
                e.put("confidence_score", json!(v.as_f64().unwrap_or(1.0)));
            }
            e.put("confidence", json!("INFERRED"));
        }
        Some(Value::String(text))
            if !crate::validate::VALID_CONFIDENCES.contains(&text.as_str()) =>
        {
            let upper = text.to_uppercase();
            if crate::validate::VALID_CONFIDENCES.contains(&upper.as_str()) {
                e.put("confidence", json!(upper));
            } else {
                if score_missing(e)
                    && let Some(score) = python_float(&text)
                {
                    e.put("confidence_score", json!(score));
                }
                e.put("confidence", json!("INFERRED"));
            }
        }
        // A structured value carries no usable confidence: INFERRED, with
        // no invented score (Graphify 0.9.105, #5086, #5088).
        Some(Value::Array(_) | Value::Object(_)) => e.put("confidence", json!("INFERRED")),
        _ => {}
    }
    if !e.get("confidence").is_some_and(truthy)
        && e.get("confidence_score").is_some_and(|v| !v.is_null())
    {
        e.put("confidence", json!("INFERRED"));
    }
}
/// Python `float(text)` for a string: surrounding whitespace, Unicode decimal
/// digits, and `_` only between two digits (PEP 515); `None` where Python
/// raises `ValueError`.
pub(crate) fn python_float(text: &str) -> Option<f64> {
    let mut ascii = String::with_capacity(text.len());
    for c in text.chars() {
        if dedup_strings::whitespace(c) {
            ascii.push(' ');
        } else if c.is_ascii() {
            ascii.push(c);
        } else if dedup_strings::decimal(c) {
            let ranges = crate::decimal_data::DECIMAL;
            let i = ranges.partition_point(|&(lo, _)| lo <= c as u32);
            ascii.push(char::from(b'0' + ((c as u32 - ranges[i - 1].0) % 10) as u8));
        } else {
            return None;
        }
    }
    if ascii.contains('_') {
        let bytes = ascii.as_bytes();
        let digit = |i: Option<usize>| i.and_then(|i| bytes.get(i)).is_some_and(u8::is_ascii_digit);
        if (0..bytes.len())
            .any(|i| bytes[i] == b'_' && !(digit(i.checked_sub(1)) && digit(Some(i + 1))))
        {
            return None;
        }
        ascii.retain(|c| c != '_');
    }
    let trimmed = ascii.trim_matches(' ');
    // Rust also reads `infinity`/`nan` in any case, with a sign; Python's
    // grammar is the same for ASCII decimal text.
    trimmed.parse::<f64>().ok()
}
/// The edge part of [`coerce_non_string_ids`], on an edge record of either
/// form: a numeric endpoint becomes its text, in place.
pub(crate) fn coerce_edge_record_ids<R: Record>(e: &mut R) {
    for key in ["source", "target", "from", "to"] {
        if let Some(v) = e.get(key).filter(|v| v.is_number()) {
            let text = json!(python_compat::string(v));
            e.put(key, text);
        }
    }
}
pub fn coerce_id(value: &Value) -> Value {
    if value.is_number() {
        json!(python_compat::string(value))
    } else {
        value.clone()
    }
}
/// Rewrite `value` in place if it is a number; strings need no copy.
fn coerce_in_place(value: &mut Value) {
    if value.is_number() {
        *value = json!(python_compat::string(value));
    }
}
pub fn coerce_non_string_ids(extraction: &mut Value) {
    for n in extraction
        .get_mut("nodes")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(v) = n.get_mut("id") {
            coerce_in_place(v);
        }
    }
    for e in extraction
        .get_mut("edges")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        // Ids are usually already strings; peek at the keys present instead
        // of probing four names per edge.
        let Some(object) = e.as_object_mut() else {
            continue;
        };
        for (key, v) in object.iter_mut() {
            if matches!(key.as_str(), "source" | "target" | "from" | "to") {
                coerce_in_place(v);
            }
        }
    }
    for he in extraction
        .get_mut("hyperedges")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        // The `members`/`node_ids` aliases are coerced too: they fold onto
        // `nodes` only after the node ids have become strings (Graphify
        // 0.9.96).
        for key in ["nodes", "members", "node_ids"] {
            for v in he
                .get_mut(key)
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                coerce_in_place(v);
            }
        }
    }
}
pub fn norm_source_file(value: &Value, root: Option<&Path>) -> Result<Value> {
    if !truthy(value) {
        return Ok(value.clone());
    }
    let mut p = value
        .as_str()
        .ok_or("Expected source_file string")?
        .replace('\\', "/");
    if paths::is_absolute_any_platform(Some(&p))
        && let Some(root) = root
    {
        if let Ok(relative) = Path::new(&p).strip_prefix(root) {
            p = fsutil::path_string(relative);
        } else if stored_paths::admitted(Some(root), Path::new(&p))
            && let (Ok(path), Ok(root)) = (
                fsutil::resolve_missing(Path::new(&p)),
                fsutil::resolve_missing(root),
            )
            && let Ok(relative) = path.strip_prefix(root)
        {
            p = fsutil::path_string(relative);
        }
    }
    Ok(json!(p))
}
pub fn norm_path(value: &str, root: Option<&Path>) -> String {
    norm_source_file(&json!(value), root)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| value.into())
}
pub fn abs_identity(value: &Value, root: Option<&Path>) -> Result<Option<String>> {
    if !truthy(value) {
        return Ok(None);
    }
    let p = value
        .as_str()
        .ok_or("Expected source_file string")?
        .replace('\\', "/");
    let path = if !paths::is_absolute_any_platform(Some(&p)) {
        root.map_or_else(|| PathBuf::from(&p), |r| r.join(&p))
    } else {
        PathBuf::from(&p)
    };
    // A source on another machine, which a stored graph or a model's answer
    // names, keeps its text and is not looked at (GHSA-g6c9-j4vm-mwq4).
    let path = if stored_paths::admitted(root, &path) {
        fsutil::resolve_missing(&path).unwrap_or(path)
    } else {
        path
    };
    Ok(Some(fsutil::path_string(&path)))
}
/// `_prune_identity`: a prune entry's path with only the scan root
/// resolved. A symlinked root is another spelling of the same corpus, but a
/// symlink inside it is its own corpus entry, so excluding it must not prune
/// its target (Graphify 0.9.120, #5273). Ancestors are resolved through the
/// guarded resolver, never the entry itself.
pub fn prune_identity(value: &Value, root: Option<&Path>) -> Result<Option<String>> {
    if !truthy(value) {
        return Ok(None);
    }
    let q = value
        .as_str()
        .ok_or("Expected source_file string")?
        .replace('\\', "/");
    let mut path = PathBuf::from(&q);
    if let Some(root) = root {
        let base = fsutil::resolve_missing(root).unwrap_or_else(|_| root.to_path_buf());
        if !paths::is_absolute_any_platform(Some(&q)) {
            path = base.join(&path);
        } else if let Ok(suffix) = path.strip_prefix(&base) {
            path = base.join(suffix);
        } else if stored_paths::admitted(Some(root), &path) {
            let found = path.ancestors().skip(1).find_map(|parent| {
                let resolved = fsutil::resolve_missing(parent).ok()?;
                (resolved == base).then(|| path.strip_prefix(parent).ok().map(|s| base.join(s)))?
            });
            if let Some(found) = found {
                path = found;
            }
        }
    }
    Ok(Some(paths::normpath(&fsutil::path_string(&path))))
}
pub fn shortest_unique_suffix(source: &str, sources: &BTreeSet<String>) -> String {
    let normalized = source.replace('\\', "/");
    let parts: Vec<_> = normalized.split('/').filter(|s| !s.is_empty()).collect();
    let others: Vec<Vec<String>> = sources
        .iter()
        .filter(|s| *s != source)
        .map(|s| {
            s.replace('\\', "/")
                .split('/')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .collect();
    for k in 1..=parts.len() {
        let suffix = &parts[parts.len() - k..];
        if others
            .iter()
            .all(|o| o[o.len().saturating_sub(k)..] != *suffix)
        {
            return suffix.join("/");
        }
    }
    parts.join("/")
}
pub fn file_label_reassignments(items: &[(Value, Value, Value)]) -> Vec<(Value, String)> {
    /// Key, source file and label of a file node.
    type FileNode = (Value, String, String);
    let mut groups: Vec<(String, Vec<FileNode>)> = Vec::new();
    let mut indices = BTreeMap::new();
    for (key, label, sf) in items {
        if crate::build_labels::is_file_node_label(label, sf) {
            let sf = python_compat::string(sf);
            let norm = sf.replace('\\', "/");
            let base = norm.rsplit('/').next().unwrap_or("").to_owned();
            let next = groups.len();
            let g = *indices.entry(base.clone()).or_insert_with(|| {
                groups.push((base, Vec::new()));
                next
            });
            groups[g]
                .1
                .push((key.clone(), sf, python_compat::string(label)));
        }
    }
    let mut out = Vec::new();
    for (base, group) in groups {
        let distinct: BTreeSet<_> = group.iter().map(|(_, s, _)| s.clone()).collect();
        if distinct.len() < 2 {
            // No collision: the bare basename. A node carried over from an
            // earlier graph can still hold the qualified label it had beside a
            // same-named file that is gone (Graphify 0.9.134, #6136).
            for (key, _, label) in group {
                if label != base {
                    out.push((key, base.clone()));
                }
            }
            continue;
        }
        let suffixes = shortest_unique_suffixes(&distinct);
        for (key, sf, _) in group {
            let suffix = suffixes[&sf].clone();
            out.push((key, suffix));
        }
    }
    out
}
/// [`shortest_unique_suffix`] of every member of `sources` against the rest,
/// splitting each path once instead of once per comparison (a large group,
/// such as every `__init__.py` of a corpus, is otherwise quadratic in splits).
fn shortest_unique_suffixes(sources: &BTreeSet<String>) -> BTreeMap<&String, String> {
    let split = sources
        .iter()
        .map(|s| {
            s.replace('\\', "/")
                .split('/')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let suffix_of = |i: usize| {
        let parts = &split[i];
        for k in 1..=parts.len() {
            let suffix = &parts[parts.len() - k..];
            if split
                .iter()
                .enumerate()
                .all(|(j, o)| j == i || o[o.len().saturating_sub(k)..] != *suffix)
            {
                return suffix.join("/");
            }
        }
        parts.join("/")
    };
    let indices = (0..split.len()).collect::<Vec<_>>();
    let workers = if split.len() >= 64 {
        crate::par::workers(None)
    } else {
        1
    };
    let suffixes = crate::par::map(&indices, workers, |&i| suffix_of(i));
    sources.iter().zip(suffixes).collect()
}
pub fn disambiguate_file_labels_in_nodes(nodes: &mut [Value]) {
    let items: Vec<_> = nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.is_object())
        .map(|(i, n)| (json!(i), n["label"].clone(), n["source_file"].clone()))
        .collect();
    for (i, label) in file_label_reassignments(&items) {
        nodes[i.as_u64().unwrap() as usize]["label"] = json!(label);
    }
}
/// `qualify_csharp_method_labels_in_nodes` (Graphify 0.9.98, #4883): the raw
/// node/edge-list form of `build::qualify_csharp_method_labels`, in place,
/// for the --no-cluster writers that bypass the graph build.
pub fn qualify_csharp_method_labels_in_nodes(nodes: &mut [Value], edges: &[Value]) {
    use crate::extractors::csharp::csharp_method_label_reassignments;
    let method_edges: Vec<(&str, &str)> = edges
        .iter()
        .filter(|e| e["relation"].as_str() == Some("method"))
        .filter_map(|e| Some((e["source"].as_str()?, e["target"].as_str()?)))
        .collect();
    if method_edges.is_empty() {
        return;
    }
    let reassigned = csharp_method_label_reassignments(
        nodes
            .iter()
            .filter(|n| n.is_object())
            .filter_map(|n| Some((n["id"].as_str()?, n))),
        method_edges,
    );
    if reassigned.is_empty() {
        return;
    }
    for n in nodes.iter_mut().filter(|n| n.is_object()) {
        if let Some(label) = n["id"].as_str().and_then(|id| reassigned.get(id)) {
            n["label"] = json!(label);
        }
    }
}
pub fn infer_merge_root(path: &Path, output_name: &str) -> Option<PathBuf> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let marker = parent.join(".graphicle_root");
    let named_output = parent.file_name().is_some_and(|n| n == output_name);
    let above = parent
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    // The marker can come with the repository: in the project's own output
    // folder it may name a folder of the project only. An output folder the
    // user keeps elsewhere (an absolute GRAPHICLE_OUT, another graph path)
    // names the project it belongs to. A folder on another machine is not
    // looked at in either (GHSA-g6c9-j4vm-mwq4).
    let project = crate::cli_commands::project_of_output(path).or_else(|| {
        (named_output && output_name != paths::OUT_DIR_NAME.as_str()).then(|| above.to_path_buf())
    });
    let recorded = match &project {
        Some(project) => crate::cli_commands::read_confined_root_marker(&marker, project)
            .filter(|root| stored_paths::Home::of(parent).admits(root)),
        None => stored_paths::root_marker(parent),
    };
    if recorded.is_some() {
        return recorded;
    }
    if named_output
        || stored_paths::present(&marker)
        || stored_paths::present(&parent.join("manifest.json"))
    {
        return fsutil::resolve_missing(above).ok();
    }
    None
}
pub fn build_prune_sets(
    sources: &[String],
    root: Option<&Path>,
    new_sources: &BTreeSet<String>,
) -> Result<(BTreeMap<String, String>, BTreeMap<String, String>)> {
    let mut set = BTreeMap::new();
    let mut abs = BTreeMap::new();
    for p in sources {
        if p.is_empty() {
            continue;
        }
        set.entry(p.clone()).or_insert_with(|| p.clone());
        if let Some(a) = prune_identity(&json!(p), root)? {
            abs.entry(a).or_insert_with(|| p.clone());
        }
    }
    for s in new_sources {
        set.remove(s);
        if let Some(a) = prune_identity(&json!(s), root)? {
            abs.remove(&a);
        }
    }
    Ok((set, abs))
}
pub fn derive_prune_root(sources: &[String], stored: &BTreeSet<String>) -> Option<String> {
    let relative: Vec<_> = stored
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| s.replace('\\', "/"))
        .filter(|s| !paths::is_absolute_any_platform(Some(s)))
        .collect();
    let mut roots = BTreeSet::new();
    for p in sources {
        let p = p.replace('\\', "/");
        if !paths::is_absolute_any_platform(Some(&p)) {
            continue;
        }
        let hits: BTreeSet<_> = relative
            .iter()
            .filter(|s| p.ends_with(&format!("/{s}")))
            .map(|s| p[..p.len() - s.len() - 1].to_owned())
            .collect();
        if hits.len() > 1 {
            return None;
        }
        roots.extend(hits);
    }
    if roots.len() == 1 {
        roots.into_iter().next()
    } else {
        None
    }
}
pub fn dedupe_nodes(nodes: &[Value]) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    let mut indices = BTreeMap::new();
    for n in nodes {
        let nid = &n["id"];
        if nid.is_null() {
            continue;
        }
        let key = scalar_key(nid).ok_or("Unhashable node ID")?;
        if let Some(&i) = indices.get(&key) {
            out[i] = n.clone();
        } else {
            indices.insert(key, out.len());
            out.push(n.clone());
        }
    }
    Ok(out)
}
/// Collapse exact parallel edges by `(source, target, relation)`, keeping the
/// first occurrence; its `type_only` marker survives only if every folded
/// duplicate carries one too ([`execution_wins`], 0.9.80), and the others'
/// provenance is folded into `also_seen` (Graphify 0.9.130, #5969).
pub fn dedupe_edges(edges: &[Value]) -> Result<Vec<Value>> {
    let mut seen: BTreeMap<_, usize> = BTreeMap::new();
    let mut out: Vec<Value> = Vec::new();
    // Each kept edge's duplicates, folded into it once at the end: a function
    // may call another thousands of times.
    let mut repeats: BTreeMap<usize, Vec<&dyn crate::record::Properties>> = BTreeMap::new();
    for e in edges {
        let key = ["source", "target", "relation"]
            .iter()
            .map(|k| scalar_key(&e[k]).ok_or("Unhashable edge identifier"))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if let Some(&index) = seen.get(&key) {
            execution_wins(&mut out[index], &mut e.clone());
            // The duplicate's place and confidence go to `also_seen`
            // (Graphify 0.9.130, #5969).
            if let Some(repeat) = e.as_object() {
                repeats.entry(index).or_default().push(repeat);
            }
            continue;
        }
        seen.insert(key, out.len());
        out.push(e.clone());
    }
    for (index, repeats) in repeats {
        if let Some(winner) = out[index].as_object_mut() {
            crate::build::fold_all_seen(winner, &repeats);
        }
    }
    Ok(out)
}
pub fn old_file_stems(path: &Path) -> Vec<String> {
    let stem = base::file_stem(Path::new(path.file_name().unwrap_or_default()));
    let parent = path
        .parent()
        .and_then(Path::file_name)
        .unwrap_or_default()
        .to_string_lossy();
    let mut out = Vec::new();
    if !parent.is_empty() && parent != "." {
        out.push(ids::make_id([format!("{parent}.{stem}")]));
    }
    out.push(ids::make_id([stem]));
    let mut seen = HashSet::new();
    out.retain(|s| !s.is_empty() && seen.insert(s.clone()));
    out
}
pub fn semantic_id_remap(nodes: &[Value], root: Option<&Path>) -> BTreeMap<String, String> {
    let mut remap = BTreeMap::new();
    for node in nodes {
        if !node.is_object() || is_ast_tier(node) {
            continue;
        }
        let Some(nid) = node["id"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        if !truthy(&node["source_file"]) {
            continue;
        }
        let source = python_compat::string(&node["source_file"]);
        let normalized = norm_path(&source, root);
        let rel = Path::new(&normalized);
        if paths::is_absolute_any_platform(Some(&normalized)) || rel.file_name().is_none() {
            continue;
        }
        let stem = ids::make_id([base::file_stem(rel)]);
        if stem.is_empty() {
            continue;
        }
        let normalized_id = ids::normalize_id(nid);
        if normalized_id == stem || normalized_id.starts_with(&format!("{stem}_")) {
            continue;
        }
        let mut forms = old_file_stems(rel);
        let raw = source.replace('\\', "/");
        if raw != normalized && paths::is_absolute_any_platform(Some(&raw)) {
            let old = ids::make_id([base::file_stem(Path::new(&raw))]);
            if !old.is_empty() && old != stem && !forms.contains(&old) {
                forms.insert(0, old);
            }
        }
        for old in forms {
            if old == stem {
                continue;
            }
            let new = if normalized_id == old {
                Some(stem.clone())
            } else {
                normalized_id
                    .strip_prefix(&format!("{old}_"))
                    .map(|entity| ids::make_id([stem.as_str(), entity]))
            };
            if let Some(new) = new {
                if new != nid {
                    remap.insert(nid.into(), new);
                }
                break;
            }
        }
    }
    remap
}
pub fn has_global_id(node: &Value) -> bool {
    matches!(
        node["metadata"]["mcp_kind"].as_str(),
        Some("mcp_command" | "mcp_package" | "env_var")
    )
}
/// `legacy_id_source_prefix` (Graphify 0.9.104, #2603, #5028): the scan-root
/// prefix a graph's stored `source_file` values carry. A build scoped to a
/// subfolder from its parent stores `source_file` relative to the build's cwd
/// (`sub/pkg/mod.py`) while every id is minted relative to the scan root
/// (`pkg_mod`); the relative `.graphify_root` marker next to the graph records
/// that offset (`sub`). `None` when there is no offset: no marker, an
/// absolute marker, `.`, or a path leaving the cwd.
pub fn legacy_id_source_prefix(graph_path: &Path) -> Option<String> {
    let marker = graph_path.parent()?.join(".graphify_root");
    let bytes = fsutil::read_local_bounded(&marker, 64 * 1024).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let text = text.trim().replace('\\', "/");
    if text.is_empty() || paths::is_absolute_any_platform(Some(&text)) {
        return None;
    }
    let prefix = paths::posix_normpath(&text);
    if matches!(prefix.as_str(), "." | "" | "..") || prefix.starts_with("../") {
        return None;
    }
    Some(prefix)
}
/// Whether a loaded graph still uses pre-#1504 node ids. `source_prefix`
/// (see [`legacy_id_source_prefix`]) is stripped from each stored
/// `source_file` before its stem is derived, since ids never include it
/// (Graphify 0.9.104, #5028).
pub fn graph_has_legacy_ids(nodes: &[Value], root: Option<&Path>, sample: i64) -> bool {
    graph_has_legacy_ids_with(nodes, root, sample, None)
}
pub fn graph_has_legacy_ids_with(
    nodes: &[Value],
    root: Option<&Path>,
    sample: i64,
    source_prefix: Option<&str>,
) -> bool {
    let prefix = source_prefix
        .filter(|p| !p.is_empty())
        .map(|p| format!("{}/", p.replace('\\', "/").trim_end_matches('/')));
    let mut checked = 0;
    for node in nodes {
        if !node.is_object() || node["source_location"] != "L1" || has_global_id(node) {
            continue;
        }
        let Some(nid) = node["id"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        if !truthy(&node["source_file"]) {
            continue;
        }
        let mut source = norm_path(&python_compat::string(&node["source_file"]), root);
        if paths::is_absolute_any_platform(Some(&source)) {
            continue;
        }
        if let Some(stripped) = prefix.as_deref().and_then(|p| source.strip_prefix(p)) {
            source = stripped.to_string();
        }
        let rel = Path::new(&source);
        if rel.file_name().is_none() {
            continue;
        }
        let stem = ids::make_id([base::file_stem(rel)]);
        if stem.is_empty() {
            continue;
        }
        let norm = ids::normalize_id(nid);
        if norm != stem
            && !norm.starts_with(&format!("{stem}_"))
            && old_file_stems(rel)
                .iter()
                .any(|old| old != &stem && (norm == *old || norm.starts_with(&format!("{old}_"))))
        {
            return true;
        }
        checked += 1;
        if checked >= sample {
            break;
        }
    }
    false
}
pub fn doc_twin_remap(nodes: &[Value]) -> BTreeMap<String, String> {
    let by_id: BTreeMap<_, _> = nodes
        .iter()
        .filter(|n| n.is_object() && truthy(&n["id"]))
        .map(|n| (python_compat::string(&n["id"]), n))
        .collect();
    let mut remap = BTreeMap::new();
    for (nid, node) in &by_id {
        let Some(bare_id) = nid.strip_suffix("_doc") else {
            continue;
        };
        let Some(bare) = by_id.get(bare_id) else {
            continue;
        };
        // The bare record must be a page or file node; an AST record or a
        // heading at the `_doc` id is never a semantic twin (Graphify
        // 0.9.112, 66a6e8df).
        if truthy(&node["source_file"])
            && bare["source_file"] == node["source_file"]
            && node["file_type"] == "document"
            && bare["file_type"] == "document"
            && node["node_kind"] != "heading"
            && node["_origin"] != "ast"
            && bare["node_kind"] != "heading"
            && (bare["node_kind"] == "page"
                || crate::build_labels::is_file_node_label(&bare["label"], &node["source_file"]))
        {
            remap.insert(bare_id.into(), nid.clone());
        }
    }
    remap
}
pub fn deduplicate_by_label(
    nodes: &[Value],
    edges: &[Value],
) -> Result<(Vec<Value>, Vec<Value>, Vec<String>)> {
    let mut canonical = Vec::<Value>::new();
    let mut indices = BTreeMap::new();
    let mut remap = BTreeMap::<String, String>::new();
    let suffix = |s: &str| {
        let s = s.strip_suffix('\n').unwrap_or(s);
        s.rsplit_once("_c")
            .is_some_and(|(_, tail)| !tail.is_empty() && tail.chars().all(dedup_strings::decimal))
    };
    for n in nodes {
        let key = dedup::norm(n.get("label").unwrap_or(&n["id"]));
        if key.is_empty() {
            continue;
        }
        let nid = n["id"].as_str().ok_or("Expected node ID")?;
        if let Some(&i) = indices.get(&key) {
            let old: &Value = &canonical[i];
            let oldid = old["id"].as_str().ok_or("Expected node ID")?;
            let win = if suffix(nid) && !suffix(oldid) {
                false
            } else if suffix(oldid) && !suffix(nid) {
                true
            } else {
                nid.chars().count() < oldid.chars().count()
            };
            if win {
                remap.insert(oldid.into(), nid.into());
                canonical[i] = n.clone();
            } else {
                remap.insert(nid.into(), oldid.into());
            }
        } else {
            indices.insert(key, canonical.len());
            canonical.push(n.clone());
        }
    }
    if remap.is_empty() {
        return Ok((nodes.to_vec(), edges.to_vec(), Vec::new()));
    }
    // A canonical node replaced later leaves earlier aliases on an id that
    // is no longer a node: aim every alias at the end of its chain, once,
    // after the pass (a scan per replacement was quadratic in duplicates).
    // A chain only grows by a strictly better id, so it is short; the hop
    // bound also stops on a node listed twice under the same id.
    let keys: Vec<String> = remap.keys().cloned().collect();
    for key in keys {
        let mut target = remap[&key].clone();
        for _ in 0..remap.len() {
            match remap.get(&target) {
                Some(next) if *next != target => target = next.clone(),
                _ => break,
            }
        }
        remap.insert(key, target);
    }
    let mut out = Vec::new();
    for edge in edges {
        let mut e = edge.clone();
        for key in ["source", "target"] {
            let raw = e[key].as_str().ok_or("Expected edge endpoint")?;
            if let Some(new) = remap.get(raw) {
                e[key] = json!(new);
            }
        }
        if e["source"] != e["target"] {
            out.push(e);
        }
    }
    Ok((
        canonical,
        out,
        vec![format!(
            "[graphicle] Deduplicated {} duplicate node(s) by label.",
            remap.len()
        )],
    ))
}
pub fn tier_replacement_sources(
    chunks: &[Value],
    root: Option<&Path>,
    ast_sources: Option<&[String]>,
) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut explicit: BTreeSet<String> = ast_sources
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .cloned()
        .collect();
    for chunk in chunks {
        for source in chunk["extracted_sources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| truthy(v))
        {
            explicit.insert(python_compat::string(source));
        }
    }
    let mut ast = BTreeSet::new();
    let mut semantic = BTreeSet::new();
    let explicit_present = !explicit.is_empty();
    let add = |set: &mut BTreeSet<String>, source: String| {
        set.insert(source.clone());
        let norm = norm_path(&source, root);
        if !norm.is_empty() {
            set.insert(norm);
        }
    };
    // A failed source keeps its last good records: failure metadata
    // overrides dispatch provenance (Graphify 0.9.109, #5189).
    let failed = chunks
        .iter()
        .flat_map(|c| c["failed_sources"].as_array().into_iter().flatten())
        .filter(|v| truthy(v))
        .flat_map(|v| {
            let s = python_compat::string(v);
            [norm_path(&s, root), s]
        })
        .filter(|s| !s.is_empty())
        .collect::<BTreeSet<_>>();
    for sf in explicit {
        add(&mut ast, sf);
    }
    for chunk in chunks {
        for n in chunk["nodes"].as_array().into_iter().flatten() {
            if !n.is_object() || !truthy(&n["source_file"]) {
                continue;
            }
            if is_ast_tier(n) {
                if !explicit_present {
                    add(&mut ast, python_compat::string(&n["source_file"]));
                }
            } else {
                add(&mut semantic, python_compat::string(&n["source_file"]));
            }
        }
    }
    if !failed.is_empty() {
        ast.retain(|s| !failed.contains(s) && !failed.contains(&norm_path(s, root)));
    }
    (ast, semantic)
}

#[cfg(test)]
mod suffix_tests {
    use super::{shortest_unique_suffix, shortest_unique_suffixes};
    use std::collections::BTreeSet;

    /// The grouped computation gives each member what the one-by-one
    /// comparison gives, including nested, repeated, Windows-separated and
    /// fully identical tails, on groups large enough to run in parallel.
    #[test]
    fn grouped_suffixes_match_one_by_one() {
        let mut groups: Vec<BTreeSet<String>> = vec![
            ["a/b/c.py", "d/b/c.py", "c.py", "x\\b\\c.py", "b/c.py"]
                .into_iter()
                .map(String::from)
                .collect(),
            [
                "pkg/__init__.py",
                "pkg/sub/__init__.py",
                "other/pkg/__init__.py",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
        ];
        groups.push(
            (0..150)
                .map(|i| format!("r{}/m{}/s{}/__init__.py", i % 7, i % 11, i))
                .chain(["__init__.py".into(), "//__init__.py".into()])
                .collect(),
        );
        for group in groups {
            let grouped = shortest_unique_suffixes(&group);
            for source in &group {
                assert_eq!(
                    grouped[source],
                    shortest_unique_suffix(source, &group),
                    "{source}"
                );
            }
        }
    }
}

#[cfg(test)]
mod deduplicate_by_label_tests {
    use super::deduplicate_by_label;
    use serde_json::json;

    #[test]
    fn edge_aliases_follow_repeatedly_replaced_canonical_id() {
        let nodes = vec![
            json!({"id": "long_identifier", "label": "Same"}),
            json!({"id": "mid", "label": "Same"}),
            json!({"id": "x", "label": "Same"}),
            json!({"id": "other", "label": "Other"}),
        ];
        let edges = vec![
            json!({"source": "long_identifier", "target": "other"}),
            json!({"source": "mid", "target": "other"}),
        ];

        let (nodes, edges, _) = deduplicate_by_label(&nodes, &edges).unwrap();

        assert!(nodes.iter().any(|node| node["id"] == "x"));
        assert!(edges.iter().all(|edge| edge["source"] == "x"));
        assert!(edges.iter().all(|edge| edge["target"] == "other"));
    }
}

/// `_repair_extraction_field_types` (Graphify 0.9.122, d94f0ed4, #5539):
/// before dedup and assembly, a node whose id is no string and an edge
/// whose relation or endpoint is no string are dropped; a non-string
/// label becomes the `name` alias (else the id), a non-string source_file
/// becomes "". The edges are those in `extraction` and those held beside
/// it. Returns the warning, if anything was dropped or repaired.
pub(crate) fn repair_extraction_field_types<E: crate::record::EdgeItem>(
    extraction: &mut Value,
    beside: &mut Vec<E>,
) -> Option<String> {
    let (mut dropped_nodes, mut dropped_edges, mut repaired) = (0usize, 0usize, 0usize);
    if let Some(nodes) = extraction.get_mut("nodes").and_then(Value::as_array_mut) {
        nodes.retain_mut(|node| {
            let Some(n) = node.as_object_mut() else {
                return true;
            };
            if n.get("id").is_some_and(|id| !id.is_string()) {
                dropped_nodes += 1;
                return false;
            }
            if n.get("label").is_some_and(|l| !l.is_string()) {
                let label = match n.get("name") {
                    Some(Value::String(alias)) if !alias.is_empty() => alias.clone(),
                    _ => n
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                };
                n.insert("label".into(), json!(label));
                repaired += 1;
            }
            if n.get("source_file").is_some_and(|s| !s.is_string()) {
                n.insert("source_file".into(), json!(""));
                repaired += 1;
            }
            true
        });
    }
    fn keep<R: Record>(e: &mut R, dropped: &mut usize, repaired: &mut usize) -> bool {
        if e.get("relation").is_some_and(|r| !r.is_string()) {
            fold_edge_record_aliases(e);
        }
        let bad_endpoint =
            [("source", "from"), ("target", "to")]
                .iter()
                .any(|(canonical, alias)| {
                    let value = e.get(canonical).or_else(|| e.get(alias));
                    value.is_some_and(|v| !v.is_string())
                });
        if e.get("relation").is_some_and(|r| !r.is_string()) || bad_endpoint {
            *dropped += 1;
            return false;
        }
        if e.get("source_file").is_some_and(|s| !s.is_string()) {
            e.put("source_file", json!(""));
            *repaired += 1;
        }
        true
    }
    if let Some(edges) = extraction.get_mut("edges").and_then(Value::as_array_mut) {
        edges.retain_mut(|edge| match edge.as_object_mut() {
            Some(e) => keep(e, &mut dropped_edges, &mut repaired),
            None => true,
        });
    }
    beside.retain_mut(|edge| match edge.record_mut() {
        Some(e) => keep(e, &mut dropped_edges, &mut repaired),
        None => true,
    });
    (dropped_nodes + dropped_edges + repaired > 0).then(|| {
        format!(
            "[graphicle] WARNING: malformed field types: skipped {dropped_nodes} node(s) \
             and {dropped_edges} edge(s), repaired {repaired} field(s)."
        )
    })
}

#[cfg(test)]
mod tests {
    use super::infer_merge_root;
    use std::fs;

    #[test]
    fn an_output_folder_outside_the_project_keeps_its_root() {
        let dir = tempfile::tempdir().unwrap();
        let top = crate::fsutil::plain_root(&dir.path().canonicalize().unwrap());
        let (proj, out) = (top.join("work/proj"), top.join("graphs/proj"));
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(&out).unwrap();
        let gp = out.join("graph.json");
        fs::write(&gp, "{}").unwrap();
        let marker = out.join(".graphicle_root");
        fs::write(&marker, proj.display().to_string()).unwrap();
        assert_eq!(infer_merge_root(&gp, ".graphicle"), Some(proj.clone()));
        assert_eq!(crate::cli_commands::graph_root_for(&gp), proj);
        // Not a folder that is gone, nor one on another machine.
        for bad in [
            top.join("gone").display().to_string(),
            "//attacker-host/share/proj".to_string(),
        ] {
            fs::write(&marker, &bad).unwrap();
            assert_eq!(
                infer_merge_root(&gp, ".graphicle"),
                Some(top.join("graphs")),
                "{bad}"
            );
            assert_eq!(crate::cli_commands::graph_root_for(&gp), out, "{bad}");
        }
    }

    #[test]
    fn infer_merge_root_confines_marker_inside_default_root() {
        let dir = tempfile::tempdir().unwrap();
        let top = crate::fsutil::plain_root(&dir.path().canonicalize().unwrap());
        let proj = top.join("proj");
        let out = proj.join(".graphicle");
        let sub = proj.join("packages/app");
        let outside = top.join("outside");
        fs::create_dir_all(&out).unwrap();
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let gp = out.join("graph.json");
        fs::write(&gp, "{}").unwrap();

        fs::write(
            out.join(".graphicle_root"),
            format!("\u{feff}{}\n", sub.display()),
        )
        .unwrap();
        assert_eq!(infer_merge_root(&gp, ".graphicle"), Some(sub));

        for bad in [
            outside.display().to_string(),
            format!("{}/../outside", proj.display()),
            "//attacker-host/share/proj".to_string(),
            "x".repeat(4097),
        ] {
            fs::write(out.join(".graphicle_root"), &bad).unwrap();
            assert_eq!(
                infer_merge_root(&gp, ".graphicle"),
                Some(proj.clone()),
                "bad marker: {bad}"
            );
        }

        #[cfg(unix)]
        {
            let link_out = proj.join("link_escape");
            std::os::unix::fs::symlink(&outside, &link_out).unwrap();
            fs::write(out.join(".graphicle_root"), "link_escape").unwrap();
            assert_eq!(infer_merge_root(&gp, ".graphicle"), Some(proj));
        }
    }
}
