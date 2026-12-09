// Adapted from Graphify 0.9.128 (b2d70c5c), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/shopify_theme_json.py
// Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/shopify_theme_json.py
//! Shopify theme JSON extractor (deterministic).
//!
//! Links the JSON files that describe page structure in an Online Store 2.0
//! theme to the Liquid files they place, so `affected
//! sections/featured.liquid` lists the templates and section groups that use
//! it:
//!
//! * `templates/*.json` and `sections/*.json` (section groups, with their
//!   `.context.<x>.json` variants): each `sections` entry ->
//!   `sections/<type>.liquid` (`imports`), each nested `blocks` entry ->
//!   `blocks/<type>.liquid` when that file exists (`imports`).
//! * `config/settings_data.json`: the same for `current.sections` and each
//!   `presets.<name>.sections`.
//! * `config/settings_schema.json`: `"t:key"` strings -> the key in the
//!   single `locales/*.default.schema.json` (`references`), and one node per
//!   global setting (`contains`).
//!
//! Routing gate: [`is_shopify_theme_json_path`] is true only for those paths
//! inside a theme root (an ancestor with `layout/theme.liquid`); any other
//! JSON keeps the generic routing. A leading `/* ... */` banner is ignored;
//! a file that does not parse yields only its file node. Placement edges
//! follow sorted key order and point at line 1.
use super::liquid::{
    Collector, collector, find_theme_root, safe_component, setting_node, settings_schema_items,
    strip_json_comments,
};
use crate::{fsutil, inputs};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

const MAX_JSON_BYTES: u64 = 1024 * 1024;
/// `config/settings_schema.json` may be larger than [`MAX_JSON_BYTES`] (as
/// upstream allows), up to the size the settings index reads (8 MiB); a
/// larger one yields only its file node (upstream reads any size).
const MAX_SETTINGS_SCHEMA_BYTES: u64 = 8 * 1024 * 1024;
const MAX_DEPTH: usize = 32;

/// Theme root and the path parts below it, or `None` outside a theme.
fn relative_parts(path: &Path) -> Option<(PathBuf, Vec<String>)> {
    let path = crate::detect_ignore::absolute_lexical(path);
    let root = find_theme_root(&path)?;
    let rel = path.strip_prefix(&root).ok()?;
    let parts = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some((root, parts))
}

fn is_settings(parts: &[String], name: &str) -> bool {
    parts.len() == 2 && parts[0] == "config" && parts[1] == name
}

/// True for a theme template, section group or settings file inside a theme
/// root.
pub fn is_shopify_theme_json_path(path: &Path) -> bool {
    if !crate::path_syntax::suffix(&path.file_name().unwrap_or_default().to_string_lossy())
        .eq_ignore_ascii_case(".json")
    {
        return false;
    }
    let Some((_, parts)) = relative_parts(path) else {
        return false;
    };
    match parts.first().map(String::as_str) {
        Some("templates") => (2..=3).contains(&parts.len()),
        Some("sections") => parts.len() == 2,
        _ => {
            is_settings(&parts, "settings_schema.json") || is_settings(&parts, "settings_data.json")
        }
    }
}

fn is_app(block_type: &str) -> bool {
    block_type.starts_with("shopify://") || block_type.starts_with('@')
}

fn sorted_entries(map: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut entries: Vec<(&String, &Value)> = map.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    entries
}

/// Edge to `blocks/<type>.liquid` for each nested block that has such a
/// file.
fn walk_blocks(blocks: Option<&Value>, out: &mut Collector, depth: usize) {
    let Some(Value::Object(blocks)) = blocks.filter(|_| depth <= MAX_DEPTH) else {
        return;
    };
    for (_, entry) in sorted_entries(blocks) {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        if let Some(block_type) = entry.get("type").and_then(Value::as_str)
            && !is_app(block_type)
            && safe_component(block_type)
        {
            let target = out.root.join("blocks").join(format!("{block_type}.liquid"));
            if out.probe_file(&target) {
                out.file_edge("imports", "block", block_type, &target, 1);
            }
        }
        walk_blocks(entry.get("blocks"), out, depth + 1);
    }
}

fn place_sections(data: &Map<String, Value>, out: &mut Collector) {
    let Some(Value::Object(sections)) = data.get("sections") else {
        return;
    };
    for (_, entry) in sorted_entries(sections) {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let Some(section_type) = entry.get("type").and_then(Value::as_str) else {
            continue;
        };
        if is_app(section_type) || !safe_component(section_type) {
            continue;
        }
        // `_blocks` is a section type Shopify provides; it has no
        // `sections/` file.
        if section_type != "_blocks" {
            let target = out
                .root
                .join("sections")
                .join(format!("{section_type}.liquid"));
            out.file_edge("imports", "section", section_type, &target, 1);
        }
        walk_blocks(entry.get("blocks"), out, 0);
    }
}

/// Section and block placement from a theme template or section group; only
/// the file node when the JSON cannot be read or parsed.
pub fn extract_shopify_theme_json(path: &Path) -> Value {
    let path = crate::detect_ignore::absolute_lexical(path);
    let found = relative_parts(&path);
    let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut out = collector(&path, found.as_ref().map_or(&parent, |f| &f.0));
    let empty = |out: Collector| json!({"nodes": out.nodes, "edges": out.edges});
    let Some((_, parts)) = found else {
        return empty(out);
    };
    let schema = is_settings(&parts, "settings_schema.json");
    let limit = if schema {
        MAX_SETTINGS_SCHEMA_BYTES
    } else {
        MAX_JSON_BYTES
    };
    if fsutil::local_metadata(&path).is_ok_and(|m| m.len() > limit) {
        return empty(out);
    }
    inputs::content(&path);
    let Ok(src) = super::base::read_source_text(&path, true) else {
        return empty(out);
    };
    let Ok(data) = serde_json::from_str::<Value>(&strip_json_comments(&src)) else {
        return empty(out);
    };
    if schema {
        out.schema_keys(&data, &src, 1);
        let root = out.root.clone();
        for (sid, line) in settings_schema_items(&root) {
            let node = setting_node(&root, &sid, line);
            out.edges.push(json!({
                "source": out.file_id, "target": node["id"], "relation": "contains",
                "confidence": "EXTRACTED", "confidence_score": 1.0,
                "source_file": fsutil::path_string(&path), "source_location": format!("L{line}"),
                "weight": 1.0,
            }));
            // Two setting ids can share a node id (`make_id` folds `-` and
            // `_`): one node (upstream adds it twice).
            out.declare(node);
        }
    } else if is_settings(&parts, "settings_data.json") {
        if let Value::Object(data) = &data {
            let mut scopes = vec![data.get("current")];
            if let Some(Value::Object(presets)) = data.get("presets") {
                scopes.extend(sorted_entries(presets).into_iter().map(|(_, v)| Some(v)));
            }
            for scope in scopes.into_iter().flatten() {
                if let Value::Object(scope) = scope {
                    place_sections(scope, &mut out);
                }
            }
        }
    } else if let Value::Object(data) = &data {
        place_sections(data, &mut out);
    }
    empty(out)
}
