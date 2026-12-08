// Adapted from Graphify 0.9.103 (16218bfc), Apache-2.0; see NOTICE.md.
// Upstream: graphify/validate.py
//! Port of graphify/validate.py at 20a20d30d8e7eef77675651f0199d87f913bd3e7.
use crate::{
    Result,
    python_compat::{repr, scalar_key, string},
    record::{EdgeItem, Record},
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub const VALID_FILE_TYPES: &[&str] =
    &["code", "concept", "document", "image", "paper", "rationale"];
pub const VALID_CONFIDENCES: &[&str] = &["AMBIGUOUS", "EXTRACTED", "INFERRED"];
pub const REQUIRED_NODE_FIELDS: &[&str] = &["file_type", "id", "label", "source_file"];
pub const REQUIRED_EDGE_FIELDS: &[&str] =
    &["confidence", "relation", "source", "source_file", "target"];

/// Preserve the reference's checks and diagnostics. Required-field diagnostics
/// use a stable order; upstream iterates an unordered Python set.
pub fn validate_extraction(data: &Value) -> Result<Vec<String>> {
    validate_extraction_with(data, true)
}
/// [`validate_extraction`] without the "does not match any node id" errors
/// when `dangling` is false (every other error, in the same order): callers
/// that discard those skip indexing the node ids and checking every endpoint.
pub fn validate_extraction_with(data: &Value, dangling: bool) -> Result<Vec<String>> {
    let none: &[Value] = &[];
    validate_extraction_beside(data, none, dangling)
}
/// [`validate_extraction_with`] for an extraction whose edges are held beside
/// it: `beside` continues the array `data` holds under `edges` (the build
/// leaves an empty one there), with the same errors in the same order as when
/// they are that array's items.
pub(crate) fn validate_extraction_beside<R: Record, E: EdgeItem<Record = R>>(
    data: &Value,
    beside: &[E],
    dangling: bool,
) -> Result<Vec<String>> {
    let Some(data) = data.as_object() else {
        return Ok(vec!["Extraction must be a JSON object".into()]);
    };
    let mut errors = Vec::new();
    let mut node_ids = BTreeSet::new();
    // Whether any node has a hashable id (Python's `bool(node_ids)`).
    let mut any_id = false;
    match data.get("nodes") {
        None => errors.push("Missing required key 'nodes'".into()),
        Some(Value::Array(nodes)) => {
            for (i, node) in nodes.iter().enumerate() {
                let Some(node) = node.as_object() else {
                    errors.push(format!("Node {i} must be an object"));
                    continue;
                };
                let unknown = json!("?");
                let id = node.get("id").unwrap_or(&unknown);
                for field in REQUIRED_NODE_FIELDS {
                    if !node.contains_key(*field) {
                        errors.push(format!(
                            "Node {i} (id={}) missing required field '{field}'",
                            repr(id)
                        ));
                    }
                }
                if let Some(id) = node.get("id") {
                    // Only string ids are node ids (Graphify 0.9.122,
                    // d94f0ed4, #5539).
                    match id {
                        Value::String(_) => {
                            if dangling && let Some(key) = scalar_key(id) {
                                node_ids.insert(key);
                            }
                            any_id = true;
                        }
                        other if scalar_key(other).is_some() => {
                            errors.push(format!("Node {i} id must be a string"));
                        }
                        other => errors.push(format!(
                            "Node {i} has non-hashable id {} - id must be a string",
                            repr(other)
                        )),
                    }
                }
                for field in ["label", "source_file"] {
                    if node.get(field).is_some_and(|v| !v.is_string()) {
                        errors.push(format!("Node {i} {field} must be a string"));
                    }
                }
                // A structured value is reported, not hashed (Graphify
                // 0.9.105, #5086, #5088).
                if let Some(kind) = node.get("file_type")
                    && !kind.as_str().is_some_and(|k| VALID_FILE_TYPES.contains(&k))
                {
                    errors.push(format!(
                        "Node {i} (id={}) has invalid file_type '{}' - must be one of {}",
                        repr(id),
                        string(kind),
                        repr(&json!(VALID_FILE_TYPES))
                    ));
                }
            }
        }
        _ => errors.push("'nodes' must be a list".into()),
    }
    let edge_list = if data.contains_key("edges") {
        data.get("edges")
    } else {
        data.get("links")
    };
    match edge_list {
        None | Some(Value::Null) => errors.push("Missing required key 'edges'".into()),
        Some(Value::Array(edges)) => {
            let check = EdgeCheck {
                any_id,
                dangling,
                node_ids: &node_ids,
            };
            for (i, edge) in edges.iter().enumerate() {
                check.edge(i, edge.as_object(), &mut errors)?;
            }
            for (i, edge) in beside.iter().enumerate() {
                check.edge(edges.len() + i, edge.record(), &mut errors)?;
            }
        }
        _ => errors.push("'edges' must be a list".into()),
    }
    Ok(errors)
}
/// The per-edge checks of [`validate_extraction_with`].
struct EdgeCheck<'a> {
    any_id: bool,
    dangling: bool,
    node_ids: &'a BTreeSet<crate::python_compat::ScalarKey>,
}
impl EdgeCheck<'_> {
    /// Edge `i`, given as its record (`None`: the item is no object).
    fn edge<R: Record>(&self, i: usize, edge: Option<&R>, errors: &mut Vec<String>) -> Result<()> {
        let Self {
            any_id,
            dangling,
            node_ids,
        } = *self;
        let Some(edge) = edge else {
            errors.push(format!("Edge {i} must be an object"));
            return Ok(());
        };
        for field in REQUIRED_EDGE_FIELDS {
            if edge.get(field).is_none() {
                errors.push(format!("Edge {i} missing required field '{field}'"));
            }
        }
        if let Some(confidence) = edge.get("confidence")
            && !confidence
                .as_str()
                .is_some_and(|c| VALID_CONFIDENCES.contains(&c))
        {
            errors.push(format!(
                "Edge {i} has invalid confidence '{}' - must be one of {}",
                string(confidence),
                repr(&json!(VALID_CONFIDENCES))
            ));
        }
        for field in ["relation", "source_file"] {
            if edge.get(field).is_some_and(|v| !v.is_string()) {
                errors.push(format!("Edge {i} {field} must be a string"));
            }
        }
        // Graphify 0.9.122 (d94f0ed4, #5539): a hashable non-string
        // endpoint is an error of its own; only a string is looked up.
        for endpoint in ["source", "target"] {
            let Some(value) = edge.get(endpoint) else {
                continue;
            };
            if !value.is_string() {
                if scalar_key(value).is_none() {
                    errors.push(format!(
                        "Edge {i} {endpoint} {} is non-hashable - must be a string",
                        repr(value)
                    ));
                } else {
                    errors.push(format!("Edge {i} {endpoint} must be a string"));
                }
                continue;
            }
            // Python's `bool(node_ids)` short-circuit; the lookup only when
            // dangling endpoints are reported.
            if !any_id || !dangling {
                continue;
            }
            if let Some(key) = scalar_key(value)
                && !node_ids.contains(&key)
            {
                errors.push(format!(
                    "Edge {i} {endpoint} '{}' does not match any node id",
                    string(value)
                ));
            }
        }
        Ok(())
    }
}

pub fn assert_valid(data: &Value) -> Result<()> {
    let errors = validate_extraction(data)?;
    if errors.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "Extraction JSON has {} error(s):\n{}",
            errors.len(),
            errors
                .iter()
                .map(|error| format!("  • {error}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
        .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_ids_do_not_hide_dangling_references() {
        let data = json!({"nodes":[{"id":"a","label":"A","file_type":"code","source_file":"a.py"},{"id":["bad"],"label":"B","file_type":"code","source_file":"b.py"}],"edges":[{"source":"a","target":"missing","relation":"calls","confidence":"EXTRACTED","source_file":"a.py"}]});
        let errors = validate_extraction(&data).unwrap();
        assert_eq!(errors.len(), 2);
        assert!(errors[0].contains("non-hashable"));
        assert!(errors[1].contains("does not match"));
    }
    #[test]
    fn links_fallback_and_python_scalar_identity_are_preserved() {
        let data = json!({"nodes":[{"id":true,"label":"A","file_type":"code","source_file":"a"}],"links":[{"source":1,"target":1.0,"relation":"calls","confidence":"EXTRACTED","source_file":"a"}]});
        // Graphify 0.9.122 (d94f0ed4, #5539): non-string ids and endpoints
        // are reported, each as "must be a string".
        assert_eq!(
            validate_extraction(&data).unwrap(),
            [
                "Node 0 id must be a string",
                "Edge 0 source must be a string",
                "Edge 0 target must be a string"
            ]
        );
        assert!(assert_valid(&json!({"nodes":[],"edges":null,"links":[]})).is_err());
    }
}
