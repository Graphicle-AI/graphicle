// Adapted from Graphify 0.9.112 (4a62bb09), Apache-2.0; see NOTICE.md.
// Upstream: graphify/pascal_class_resolution.py
//! Pascal and Delphi base classes resolved to their declaration (#5280).
//!
//! The per-file extractor finds a base class by file name alone (`TFooBar`
//! in `FooBar.pas`), so a class declared in a unit named anything else
//! arrives as one stub per inheriting file. With the whole corpus merged,
//! this pass retargets those `inherits` edges onto the node that declares
//! the class: something `contains` a declared type, nothing contains a
//! stub. The declaration must be unique, or unique among the units the
//! inheriting file imports; otherwise the stub is kept. Edges are retargeted
//! in place and never added or removed. Registered before
//! `pascal_inherited_calls`, which walks the repaired chain.
use crate::{
    Result,
    extract::per_file::PerFile,
    pascal_resolution::PASCAL_SUFFIXES,
    resolver_registry::{Rec, rs},
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

fn is_pascal(source_file: &str) -> bool {
    let lowered = source_file.to_lowercase();
    PASCAL_SUFFIXES.iter().any(|s| lowered.ends_with(s))
}
pub fn resolve_pascal_base_classes(
    per_file: &[Value],
    nodes: &[Value],
    edges: &mut Vec<Value>,
) -> Result<()> {
    resolve_pascal_base_classes_any(per_file, nodes, edges)
}
/// [`resolve_pascal_base_classes`] over the edges in either form.
pub fn resolve_pascal_base_classes_any<P: PerFile, E: Rec>(
    _per_file: &[P],
    nodes: &[Value],
    edges: &mut [E],
) -> Result<()> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let node_by_id = nodes
        .iter()
        .map(|n| (s(n, "id"), n))
        .collect::<BTreeMap<_, _>>();
    let file_of = |id: &str| node_by_id.get(id).map(|n| s(n, "source_file"));
    let mut declared: BTreeSet<String> = BTreeSet::new();
    let mut imports_of: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for e in edges.iter() {
        match rs(e, "relation") {
            "contains" => {
                declared.insert(rs(e, "target").to_string());
            }
            "imports" => {
                if let (Some(source), Some(target)) =
                    (file_of(rs(e, "source")), file_of(rs(e, "target")))
                    && !source.is_empty()
                    && !target.is_empty()
                {
                    imports_of.entry(source).or_default().insert(target);
                }
            }
            _ => {}
        }
    }
    // Declared Pascal types by name; Pascal is case-insensitive. Routines
    // render as `Name()`, and only types can be inherited from.
    let mut by_name: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for n in nodes {
        let id = s(n, "id");
        let label = s(n, "label");
        if !declared.contains(&id)
            || !is_pascal(&s(n, "source_file"))
            || label.is_empty()
            || label.ends_with("()")
        {
            continue;
        }
        by_name.entry(label.to_lowercase()).or_default().push(id);
    }
    if by_name.is_empty() {
        return Ok(());
    }
    let declaration_for = |name: &str, from_file: &str| -> Option<String> {
        let candidates = by_name.get(&name.to_lowercase())?;
        if let [only] = candidates.as_slice() {
            return Some(only.clone());
        }
        let visible = imports_of.get(from_file)?;
        let scoped = candidates
            .iter()
            .filter(|id| file_of(id).is_some_and(|f| visible.contains(&f)))
            .collect::<Vec<_>>();
        match scoped.as_slice() {
            [only] => Some((*only).clone()),
            _ => None,
        }
    };
    let mut pairs = edges
        .iter()
        .filter(|e| rs(*e, "relation") == "inherits")
        .map(|e| (rs(e, "source").to_string(), rs(e, "target").to_string()))
        .collect::<BTreeSet<_>>();
    for e in edges.iter_mut() {
        if rs(e, "relation") != "inherits" || declared.contains(rs(e, "target")) {
            continue;
        }
        let (Some(stub), Some(source)) = (
            node_by_id.get(rs(e, "target")),
            node_by_id.get(rs(e, "source")),
        ) else {
            continue;
        };
        let source_file = s(source, "source_file");
        if !is_pascal(&source_file) {
            continue;
        }
        let Some(declaration) = declaration_for(&s(stub, "label"), &source_file) else {
            continue;
        };
        let source_id = rs(e, "source").to_string();
        if declaration == source_id {
            continue;
        }
        // Two stubs collapsing onto one declaration would duplicate the
        // edge; the second keeps its stub instead.
        if !pairs.insert((source_id, declaration.clone())) {
            continue;
        }
        e.rec_set_str("target", &declaration);
    }
    Ok(())
}
