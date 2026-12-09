// Adapted from Graphify 0.9.128 (b2d70c5c), Apache-2.0; see NOTICE.md.
// Upstream: graphify/dfm_resolution.py
//! A Delphi or Lazarus form (`PMain.dfm` / `.lfm`) linked to the unit that
//! implements it (`PMain.pas` / `.pp`), paired by base name as the compiler
//! pairs them: the form's class node references the unit's class of that
//! name, and each event handler stub the class's method of that name.
//! Exactly one candidate is required; otherwise nothing is emitted.
use crate::{
    Result,
    extract::per_file::PerFile,
    resolver_registry::{Rec, append_edges, edge_record, rs},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn sibling_unit_files(form_file: &str, known: &BTreeSet<&str>) -> Vec<String> {
    let lowered = form_file.to_lowercase();
    for suffix in [".dfm", ".lfm"] {
        if lowered.ends_with(suffix) {
            let base = &form_file[..form_file.len() - suffix.len()];
            return [".pas", ".pp"]
                .iter()
                .map(|s| format!("{base}{s}"))
                .filter(|f| known.contains(f.as_str()))
                .collect();
        }
    }
    vec![]
}
fn method_name(label: &str) -> String {
    let label = label.trim();
    let label = label.strip_suffix("()").unwrap_or(label);
    label
        .strip_prefix('.')
        .unwrap_or(label)
        .trim()
        .to_lowercase()
}
pub fn resolve_dfm_handlers(
    per_file: &[Value],
    nodes: &[Value],
    edges: &mut Vec<Value>,
) -> Result<()> {
    resolve_dfm_handlers_any(per_file, nodes, edges)
}
/// [`resolve_dfm_handlers`] over the edges in either form.
pub fn resolve_dfm_handlers_any<P: PerFile, E: Rec>(
    _per_file: &[P],
    nodes: &[Value],
    edges: &mut Vec<E>,
) -> Result<()> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let mut by_file: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for n in nodes {
        let sf = s(n, "source_file");
        if !sf.is_empty() {
            by_file.entry(sf).or_default().push(n);
        }
    }
    if by_file.is_empty() {
        return Ok(());
    }
    let node_by_id = nodes
        .iter()
        .map(|n| (s(n, "id"), n))
        .collect::<BTreeMap<_, _>>();
    // class id -> method name -> method ids, deduplicated (a unit emits one
    // `method` edge for the declaration and one for the implementation).
    let mut methods_of: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    for e in edges.iter() {
        if rs(e, "relation") != "method" {
            continue;
        }
        let (owner, method) = (rs(e, "source"), rs(e, "target"));
        let Some(node) = node_by_id.get(method) else {
            continue;
        };
        if owner.is_empty() {
            continue;
        }
        let bucket = methods_of
            .entry(owner.to_string())
            .or_default()
            .entry(method_name(&s(node, "label")))
            .or_default();
        if !bucket.iter().any(|m| m == method) {
            bucket.push(method.to_string());
        }
    }
    let known = by_file.keys().map(String::as_str).collect::<BTreeSet<_>>();
    let mut existing = edges
        .iter()
        .map(|e| (rs(e, "source").to_string(), rs(e, "target").to_string()))
        .collect::<BTreeSet<_>>();
    let mut added: Vec<E> = vec![];
    let mut emit = |source: String, target: String, context: &str, form: &str, location: &Value| {
        if source == target || !existing.insert((source.clone(), target.clone())) {
            return;
        }
        added.push(edge_record(json!({
            "source": source, "target": target, "relation": "references",
            "context": context, "confidence": "EXTRACTED", "confidence_score": 1.0,
            "source_file": form, "source_location": location, "weight": 1.0,
        })));
    };
    for (form_file, form_nodes) in &by_file {
        let units = sibling_unit_files(form_file, &known);
        if units.is_empty() {
            continue;
        }
        let mut unit_classes: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for unit in &units {
            for n in by_file.get(unit).into_iter().flatten() {
                let id = s(n, "id");
                if methods_of.contains_key(&id) {
                    unit_classes
                        .entry(s(n, "label").trim().to_lowercase())
                        .or_default()
                        .push(id);
                }
            }
        }
        let mut matched = vec![];
        for n in form_nodes {
            let label = s(n, "label");
            if label.ends_with("()") {
                continue;
            }
            if let Some([class]) = unit_classes
                .get(&label.trim().to_lowercase())
                .map(Vec::as_slice)
            {
                matched.push(class.clone());
                emit(
                    s(n, "id"),
                    class.clone(),
                    "form class",
                    form_file,
                    &n["source_location"],
                );
            }
        }
        if matched.is_empty() {
            continue;
        }
        for n in form_nodes {
            let label = s(n, "label");
            if !label.ends_with("()") {
                continue;
            }
            let name = method_name(&label);
            let mut targets: Vec<String> = vec![];
            for class in &matched {
                for m in methods_of
                    .get(class)
                    .and_then(|ms| ms.get(&name))
                    .into_iter()
                    .flatten()
                {
                    if !targets.contains(m) {
                        targets.push(m.clone());
                    }
                }
            }
            if let [target] = targets.as_slice() {
                emit(
                    s(n, "id"),
                    target.clone(),
                    "event impl",
                    form_file,
                    &n["source_location"],
                );
            }
        }
    }
    append_edges(edges, added);
    Ok(())
}
