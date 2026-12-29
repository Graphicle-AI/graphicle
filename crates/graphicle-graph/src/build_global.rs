// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/build.py, graphify/global_graph.py
//! build.py global-store dependencies. The rest of build.py remains on the migration ledger.
use crate::{
    Result,
    graph::Graph,
    path_syntax,
    python_compat::{self, scalar_key},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}
fn id_string(v: &Value) -> String {
    if let Value::Array(a) = v {
        format!(
            "({}{})",
            a.iter()
                .map(|v| if v.is_array() {
                    id_string(v)
                } else {
                    python_compat::repr(v)
                })
                .collect::<Vec<_>>()
                .join(", "),
            if a.len() == 1 { "," } else { "" }
        )
    } else {
        python_compat::string(v)
    }
}
/// Whether a node keeps its id in the global graph, where every project's
/// graph that names it shares one node: an external one. Its id then holds
/// no `::`, which stands after the project's name in every other id: an
/// external node called `<other project>::<symbol>` is this project's own,
/// and does not take the place of the other's.
fn keep_bare_external(node: &crate::graph::Node) -> bool {
    node.attributes.get("external").is_some_and(truthy) && !id_string(&node.id).contains("::")
}
pub fn prefix_graph_for_global(graph: &Graph, tag: &str, offset: i64) -> Result<Graph> {
    let unprefixed_keys: BTreeSet<_> = graph
        .nodes
        .iter()
        .filter(|n| keep_bare_external(n))
        .filter_map(|n| scalar_key(&n.id))
        .collect();
    let mapping: Vec<_> = graph
        .nodes
        .iter()
        .filter(|n| !keep_bare_external(n))
        .map(|n| (n.id.clone(), json!(format!("{tag}::{}", id_string(&n.id)))))
        .collect();
    for (_, new_id) in &mapping {
        if let Some(k) = scalar_key(new_id)
            && unprefixed_keys.contains(&k)
        {
            return Err("Prefixed node identifier collides with external node identifier".into());
        }
    }
    let remap: BTreeMap<_, _> = mapping
        .iter()
        .filter_map(|(old, new_id)| Some((scalar_key(old)?, new_id.clone())))
        .collect();
    let mut out = graph.relabel_copy(&mapping)?;
    for node in &mut out.nodes {
        if keep_bare_external(node) {
            continue;
        }
        node.attributes.insert("repo".into(), json!(tag));
        let local = node
            .id
            .as_str()
            .and_then(|s| s.split_once("::"))
            .map(|(_, s)| s)
            .ok_or("Prefixed node identifier must contain ::")?;
        if !node.attributes.contains_key("local_id") {
            node.attributes.insert("local_id".into(), json!(local));
        }
        if offset != 0
            && let Some(cid) = node
                .attributes
                .get("community")
                .filter(|v| v.is_boolean() || v.as_number().is_some_and(|n| !n.is_f64()))
                .cloned()
        {
            let old = cid
                .as_i64()
                .map(i128::from)
                .or_else(|| cid.as_u64().map(i128::from))
                .or_else(|| cid.as_bool().map(i128::from))
                .unwrap();
            let new = old + i128::from(offset);
            let new = if let Ok(n) = i64::try_from(new) {
                json!(n)
            } else {
                json!(
                    u64::try_from(new)
                        .map_err(|_| "Community identifier exceeds JSON integer range")?
                )
            };
            node.attributes.insert("local_community".into(), cid);
            node.attributes.insert("community".into(), new);
        }
    }
    // Preserve graph traversal order while updating edge attributes through the existing keys.
    let edges = out
        .ordered_edges()
        .iter()
        .map(|(u, v, e)| {
            (
                out.nodes[*u].id.clone(),
                out.nodes[*v].id.clone(),
                e.key.to_value(),
                e.attributes.clone(),
            )
        })
        .collect::<Vec<_>>();
    for (u, v, k, mut attrs) in edges {
        for name in ["_src", "_tgt"] {
            if let Some(value) = attrs.get(name) {
                let key =
                    scalar_key(value).ok_or("TypeError: unhashable directional edge identifier")?;
                if let Some(id) = remap.get(&key) {
                    attrs.insert(name.into(), id.clone());
                }
            }
        }
        out.add_edge(u, v, out.multigraph.then_some(k), attrs)?;
    }
    if let Some(hyperedges) = out
        .attributes
        .get_mut("hyperedges")
        .and_then(Value::as_array_mut)
    {
        for he in hyperedges {
            if let Some(he) = he.as_object_mut() {
                if let Some(members) = he.get_mut("nodes").and_then(Value::as_array_mut) {
                    for member in members {
                        if let Some(key) = scalar_key(member)
                            && let Some(new) = remap.get(&key)
                        {
                            *member = new.clone();
                        }
                    }
                }
                if let Some(id) = he.get_mut("id").filter(|v| truthy(v)) {
                    *id = json!(format!("{tag}::{}", python_compat::string(id)));
                }
            }
        }
    }
    Ok(out)
}
pub fn prune_repo_from_graph(graph: &mut Graph, tag: &str) -> Result<usize> {
    let ids = graph
        .nodes
        .iter()
        .filter(|n| n.attributes.get("repo").and_then(Value::as_str) == Some(tag))
        .map(|n| n.id.clone())
        .collect::<Vec<_>>();
    let removed = graph.remove_nodes_from(&ids)?;
    // The surviving hyperedges lose the removed members, and one left with
    // none goes, so no member id dangles (Graphify 0.9.131, #6093).
    let gone: std::collections::HashSet<&str> = ids.iter().filter_map(Value::as_str).collect();
    if !ids.is_empty()
        && let Some(hyperedges) = graph
            .attributes
            .get_mut("hyperedges")
            .and_then(Value::as_array_mut)
    {
        hyperedges.retain_mut(|he| {
            let Some(members) = he.get_mut("nodes").and_then(Value::as_array_mut) else {
                return true;
            };
            members.retain(|m| !m.as_str().is_some_and(|m| gone.contains(m)));
            !members.is_empty()
        });
    }
    Ok(removed)
}
pub fn distinct_repo_tags(paths: &[String]) -> Vec<String> {
    let dirs = paths
        .iter()
        .map(|p| {
            // Windows: `\` separates as well (`Path(p).parent.parent`).
            #[cfg(windows)]
            let p = &path_syntax::windows_posix(p);
            let mut parts = path_syntax::posix_parts(p);
            for _ in 0..2 {
                if !path_syntax::posix_name(&parts).is_empty() {
                    parts.pop();
                }
            }
            parts
        })
        .collect::<Vec<_>>();
    let mut tags = dirs
        .iter()
        .map(|p| {
            let n = path_syntax::posix_name(p);
            if n.is_empty() {
                "repo".into()
            } else {
                n.into()
            }
        })
        .collect::<Vec<String>>();
    if tags.iter().collect::<BTreeSet<_>>().len() != tags.len() {
        tags = dirs
            .iter()
            .map(|p| {
                let name = path_syntax::posix_name(p);
                let mut parent = p.clone();
                if !name.is_empty() {
                    parent.pop();
                }
                let parent = path_syntax::posix_name(&parent);
                if !parent.is_empty() && !name.is_empty() {
                    format!("{parent}_{name}")
                } else if name.is_empty() {
                    "repo".into()
                } else {
                    name.into()
                }
            })
            .collect();
    }
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    tags.into_iter()
        .map(|tag| {
            let count = seen.entry(tag.clone()).or_default();
            *count += 1;
            if *count == 1 {
                tag
            } else {
                format!("{tag}-{count}")
            }
        })
        .collect()
}

#[cfg(test)]
mod m2c_tests {
    use super::prefix_graph_for_global;
    use crate::{graph::Graph, record::Attributes};
    use serde_json::json;

    /// As in Graphify: a module that two projects use is one node, whether or
    /// not a project recorded the file that names it.
    #[test]
    fn an_external_node_with_a_source_file_keeps_its_id() {
        let mut g = Graph::new(true, false);
        let mut external = Attributes::new();
        external.insert("external".into(), json!(true));
        external.insert("source_file".into(), json!("src/a.rs"));
        g.add_node(json!("typing"), external).unwrap();
        let prefixed = prefix_graph_for_global(&g, "repoA", 0).unwrap();
        assert_eq!(prefixed.nodes[0].id, json!("typing"));
        assert!(!prefixed.nodes[0].attributes.contains_key("repo"));
    }

    #[test]
    fn external_nodes_with_source_file_or_separator_are_prefixed() {
        let mut g = Graph::new(true, false);
        let mut ext_with_src = Attributes::new();
        ext_with_src.insert("external".into(), json!(true));
        ext_with_src.insert("source_file".into(), json!("src/a.rs"));
        g.add_node(json!("id1"), ext_with_src).unwrap();

        let mut ext_with_sep = Attributes::new();
        ext_with_sep.insert("external".into(), json!(true));
        g.add_node(json!("other::id2"), ext_with_sep).unwrap();

        let prefixed = prefix_graph_for_global(&g, "repoA", 0).unwrap();
        let ids: Vec<String> = prefixed
            .nodes
            .iter()
            .map(|n| n.id.as_str().unwrap().to_string())
            .collect();
        assert!(ids.contains(&"repoA::id1".to_string()), "{ids:?}");
        assert!(ids.contains(&"repoA::other::id2".to_string()), "{ids:?}");
    }
}
