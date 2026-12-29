// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/__main__.py, graphify/cli.py
//! Incremental extraction bookkeeping and conservative stale-source pruning.
use crate::{
    Result, build, paths,
    stored_paths::{self, Home},
};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    time::Instant,
};
/// Write `value` to `path` atomically as one line of JSON, as
/// `write_json_atomic(path, value, compact=True)` does: `json.dump` with
/// `separators=(",", ":")` and ASCII escapes. The graph.json writes of the
/// command line are compact (Graphify 0.9.86, #3413).
pub(crate) fn write_json_compact(path: &Path, value: &impl serde::Serialize) -> io::Result<()> {
    // A link at the name is replaced, never written through.
    paths::write_output_json_with(path, value, None, true, true)
}
/// A JSON object without some of its keys, serialized in place:
/// `{k: v for k, v in data.items() if k not in keys}`.
pub(crate) struct Without<'a>(pub &'a Value, pub &'a [&'a str]);
impl serde::Serialize for Without<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let Some(object) = self.0.as_object() else {
            return self.0.serialize(s);
        };
        let mut map = s.serialize_map(None)?;
        for (key, value) in object {
            if !self.1.contains(&key.as_str()) {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}
pub fn ar(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}
pub fn strings(v: &Value) -> Vec<String> {
    ar(v)
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}
pub fn resolve(p: &Path) -> PathBuf {
    crate::extractors::resolution::resolved(p)
}
/// A path in the spelling the scan records (`path_string` on Windows).
fn npath(p: &Path) -> String {
    #[cfg(windows)]
    {
        paths::nfc(&crate::fsutil::path_string(p))
    }
    #[cfg(not(windows))]
    {
        paths::nfc(&p.to_string_lossy())
    }
}
/// `Path(os.path.normpath(str(base / rel)))`: on Windows the lexical
/// normal form (no case folding, so it still matches the scan's spelling);
/// elsewhere the joined path, as before.
fn anchored(base: &Path, rel: &str) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(paths::normpath(&crate::fsutil::path_string(
            &base.join(rel),
        )))
    }
    #[cfg(not(windows))]
    {
        crate::cache_paths::normalize(&base.join(rel))
    }
}
pub fn stamped(
    files: &Value,
    semantic: &Value,
    root: &Path,
    partial: &[String],
    failed: &[String],
    unverified: &[String],
) -> Value {
    let res = |s: &str| resolve(&root.join(s));
    let sources = ["nodes", "hyperedges"]
        .iter()
        .flat_map(|k| ar(&semantic[*k]))
        .filter_map(|n| n["source_file"].as_str())
        .filter(|s| !s.is_empty())
        .map(res)
        .collect::<BTreeSet<_>>();
    let partial = partial
        .iter()
        .chain(unverified)
        .map(|s| res(s))
        .collect::<BTreeSet<_>>();
    let failed = failed.iter().map(|s| res(s)).collect::<BTreeSet<_>>();
    let mut out = Map::new();
    for (k, v) in files.as_object().into_iter().flatten() {
        out.insert(
            k.clone(),
            json!(
                strings(v)
                    .into_iter()
                    .filter(|s| {
                        let p = res(s);
                        !failed.contains(&p)
                            && (!["document", "paper", "image"].contains(&k.as_str())
                                || (sources.contains(&p) && !partial.contains(&p)))
                    })
                    .collect::<Vec<_>>()
            ),
        );
    }
    Value::Object(out)
}
/// A stored graph.json. It can come with the repository: it is not read
/// through a link to another machine, and a source it names there is blanked
/// ([`stored_paths::drop_remote_sources`]).
pub fn read_graph(path: &Path) -> Result<Value> {
    use std::io::Read;
    stored_paths::check_graph_file(path)?;
    crate::security::check_own_graph_size_cap(path)?;
    let file = crate::fsutil::open_local(path).map_err(crate::Error::from)?;
    let meta = file.metadata().map_err(crate::Error::from)?;
    if !meta.is_file() {
        return Err(format!("expected regular file for graph: {}", path.display()).into());
    }
    let stamped_cap = if crate::security::check_graph_file_size_cap(path).is_ok() {
        crate::security::max_graph_file_bytes()
    } else {
        meta.len()
    };
    if meta.len() > stamped_cap {
        return Err(format!("graph file exceeds size limit: {}", path.display()).into());
    }
    let mut bytes = Vec::new();
    file.take(stamped_cap.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(crate::Error::from)?;
    if bytes.len() as u64 > stamped_cap {
        return Err(format!("graph file exceeds size limit: {}", path.display()).into());
    }
    let mut data = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))
        .map_err(crate::Error::from)?;
    stored_paths::drop_remote_sources(&mut data, &graph_home(path));
    Ok(data)
}
/// What the paths in the graph file `path` may name.
fn graph_home(path: &Path) -> Home {
    Home::of(path.parent().unwrap_or(Path::new("")))
}
pub fn stale_sources(
    graph: &Path,
    root: &Path,
    seen: &BTreeSet<String>,
    detection: &Value,
) -> (Vec<String>, usize) {
    stale_sources_in(read_graph(graph), graph, root, seen, detection)
}
/// [`stale_sources`] given the result of reading `graph` already.
pub fn stale_sources_in(
    data: Result<Value>,
    graph: &Path,
    root: &Path,
    seen: &BTreeSet<String>,
    detection: &Value,
) -> (Vec<String>, usize) {
    let Ok(data) = data else {
        return (vec![], 0);
    };
    let root = resolve(root);
    let out = resolve(
        graph
            .parent()
            .unwrap_or(Path::new("."))
            .parent()
            .unwrap_or(Path::new(".")),
    );
    // Where the scan converts Office documents (`<output>/converted`).
    let converted = graph.parent().unwrap_or(Path::new(".")).join("converted");
    let seen = seen.iter().map(|s| paths::nfc(s)).collect::<BTreeSet<_>>();
    let basenames = seen
        .iter()
        .filter_map(|s| Path::new(s).file_name())
        .map(|s| paths::nfc(&s.to_string_lossy()))
        .collect::<BTreeSet<_>>();
    let mut exact = BTreeSet::new();
    let mut prefixes = vec![];
    for key in ["ignored", "pruned_noise_dirs"] {
        for s in strings(&detection[key]) {
            let s = paths::nfc(&s);
            if s.ends_with(std::path::MAIN_SEPARATOR) || s.ends_with('/') {
                prefixes.push(s);
            } else {
                exact.insert(s);
            }
        }
    }
    for s in strings(&detection["skipped_sensitive"]) {
        exact.insert(paths::nfc(s.split(" [").next().unwrap_or("")));
    }
    let excluded = |p: &Path| {
        let values = [npath(p), npath(&resolve(p))];
        values
            .iter()
            .any(|s| exact.contains(s) || prefixes.iter().any(|pref| s.starts_with(pref)))
            || crate::detect_types::is_sensitive(p)
    };
    let home = Home::of(&root);
    let (mut checked, mut stale, mut kept) = (BTreeSet::new(), vec![], 0);
    for node in ar(&data["nodes"]) {
        let Some(sf) = node["source_file"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        if !checked.insert(sf) || sf.contains("://") {
            continue;
        }
        let p = Path::new(sf);
        if !home.admits(p) {
            continue;
        }
        // A converted Office document outside the scan root is stored by the
        // file name of its sidecar (`extract_normalize::portable_spelling`),
        // unless the root holds a file of that name: while the scan lists the
        // sidecar, the document is in the corpus and nothing left it.
        if !p.is_absolute()
            && !sf.contains(['/', '\\'])
            && crate::fsutil::may_follow(&root.join(sf))
            && !home.exists(&root.join(sf))
        {
            let sidecar = crate::detect_ignore::absolute_lexical(&converted.join(sf));
            if seen.contains(&npath(&sidecar)) || seen.contains(&npath(&resolve(&sidecar))) {
                continue;
            }
        }
        let candidates = if p.is_absolute() {
            vec![p.into()]
        } else {
            let rel = sf.replace('\\', "/");
            let mut a = vec![anchored(&root, &rel)];
            if root != out {
                a.push(anchored(&out, &rel));
            }
            a
        };
        let within = |p: &Path| crate::fsutil::path_starts_with(p, &root);
        let inside = candidates
            .into_iter()
            .filter(|p| within(p) || within(&resolve(p)))
            .collect::<Vec<_>>();
        if inside.is_empty()
            || inside
                .iter()
                .any(|p| seen.contains(&npath(p)) || seen.contains(&npath(&resolve(p))))
        {
            continue;
        }
        let alive = inside
            .iter()
            .filter(|p| crate::fsutil::may_follow(p) && home.exists(p))
            .collect::<Vec<_>>();
        if !alive.is_empty() {
            if alive.iter().all(|p| excluded(p)) {
                stale.push(sf.into());
            } else {
                kept += 1;
            }
            continue;
        }
        let rel = sf.replace('\\', "/");
        if !rel.contains('/') && basenames.contains(&paths::nfc(&rel)) {
            kept += 1;
            continue;
        }
        stale.push(sf.into());
    }
    (stale, kept)
}
/// `_zero_node_stamped_code_sources` / `_zero_node_stamped_semantic_sources`
/// (#2543, #2927): unchanged, stamped files with no node in graph.json, which
/// an incremental run re-queues. A code file the extractor declined by design
/// has a manifest row marked `ast_empty`; its zero nodes are intended, so it
/// is left alone (Graphify 0.9.94, #2879). A manifest written before the
/// marker re-queues such a file once more, and the rerun stamps the marker.
pub fn zero_sources(
    graph: &Path,
    root: &Path,
    unchanged: &[String],
    semantic: bool,
    manifest: Option<&Path>,
) -> Vec<String> {
    let mut ast_empty = BTreeSet::new();
    if let Some(manifest) = manifest.filter(|_| !semantic)
        && let Value::Object(rows) = crate::detect::load_manifest(manifest, Some(root))
    {
        for (key, row) in rows {
            if row.get("ast_empty").is_some_and(build::truthy) {
                ast_empty.insert(paths::nfc(&key));
            }
        }
    }
    let Ok(data) = read_graph(graph) else {
        return vec![];
    };
    if !data.is_object() {
        return vec![];
    }
    let root = resolve(root);
    let out = resolve(
        graph
            .parent()
            .unwrap_or(Path::new("."))
            .parent()
            .unwrap_or(Path::new(".")),
    );
    let home = Home::of(&root);
    let mut present = BTreeSet::new();
    let mut items = ar(&data["nodes"]).to_vec();
    if semantic {
        items.extend_from_slice(ar(&data["hyperedges"]));
        items.extend_from_slice(ar(&data["graph"]["hyperedges"]));
    }
    for n in &items {
        let Some(sf) = n["source_file"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        present.insert(paths::nfc(sf));
        let p = Path::new(sf);
        if p.is_absolute() {
            present.insert(npath(&home.resolved(p)));
        } else {
            for base in [&root, &out] {
                present.insert(npath(&anchored(base, &sf.replace('\\', "/"))));
            }
        }
    }
    unchanged
        .iter()
        .filter(|f| {
            let p = Path::new(f);
            if !semantic && crate::extract::get_extractor(p).is_none() {
                return false;
            }
            let absolute = resolve(p);
            let mut spellings = vec![npath(p), npath(&absolute)];
            if let Ok(rel) = absolute.strip_prefix(&root) {
                spellings.push(npath(rel));
            }
            !spellings
                .iter()
                .any(|s| present.contains(s) || ast_empty.contains(s))
        })
        .cloned()
        .collect()
}
pub fn prune_sources(graph: &Path, stale: &[String]) -> Result<usize> {
    let Ok(mut data) = read_graph(graph) else {
        return Ok(0);
    };
    if !data.is_object() {
        return Ok(0);
    }
    let stale_set: std::collections::HashSet<&str> = stale.iter().map(String::as_str).collect();
    let old = ar(&data["nodes"]);
    let mut removed_scalars = std::collections::HashSet::<String>::new();
    let mut removed_complex = Vec::<Value>::new();
    let mut ns = Vec::with_capacity(old.len());
    let mut obj_count = 0usize;
    for node in old {
        if node.is_object() {
            obj_count += 1;
        }
        let drop_node = node["source_file"]
            .as_str()
            .is_some_and(|s| stale_set.contains(s));
        if drop_node {
            let id = &node["id"];
            if !id.is_object() && !id.is_array() {
                removed_scalars.insert(id.to_string());
            } else {
                removed_complex.push(id.clone());
            }
        } else if node.is_object() {
            ns.push(node.clone());
        }
    }
    let is_removed = |v: &Value| -> bool {
        if !v.is_object() && !v.is_array() {
            removed_scalars.contains(&v.to_string())
        } else {
            removed_complex.contains(v)
        }
    };
    let n = obj_count - ns.len();
    let key = if data.get("links").is_some() {
        "links"
    } else {
        "edges"
    };
    let es = ar(&data[key])
        .iter()
        .filter(|e| {
            e.is_object()
                && !e["source_file"]
                    .as_str()
                    .is_some_and(|s| stale_set.contains(s))
                && !is_removed(&e["source"])
                && !is_removed(&e["target"])
        })
        .cloned()
        .collect::<Vec<_>>();
    let is_stale = |v: &Value| v.as_str().is_some_and(|s| stale_set.contains(s));
    // Drop stale-owned hyperedges and removed-node members, as a merge does:
    // members whose nodes are gone are dropped, and the hyperedge itself only
    // when no valid member remains; an unhashable (array or object) member
    // is dropped too, and the legacy member keys are filtered alongside
    // `nodes`. Returns the kept list and whether anything changed (Graphify
    // 0.9.130, #5961).
    let prune_hyperedges = |hyperedges: &Value| -> (Vec<Value>, bool) {
        let Some(list) = hyperedges.as_array() else {
            return (vec![], false);
        };
        let mut kept = vec![];
        let mut changed = false;
        for h in list {
            if !h.is_object() || is_stale(&h["source_file"]) {
                changed = true;
                continue;
            }
            let member_keys: Vec<&str> = ["nodes", "members", "node_ids"]
                .into_iter()
                .filter(|k| h[*k].is_array())
                .collect();
            let mut h = h.clone();
            if let Some(primary) = member_keys.first().copied() {
                let mut filtered = serde_json::Map::new();
                for key in &member_keys {
                    let valid: Vec<Value> = ar(&h[*key])
                        .iter()
                        .filter(|m| !m.is_array() && !m.is_object() && !is_removed(m))
                        .cloned()
                        .collect();
                    filtered.insert((*key).to_string(), Value::Array(valid));
                }
                if !ar(&h[primary]).is_empty() && ar(&filtered[primary]).is_empty() {
                    changed = true;
                    continue;
                }
                if member_keys.iter().any(|k| filtered[*k] != h[*k]) {
                    for (k, v) in filtered {
                        h[k] = v;
                    }
                    changed = true;
                }
            }
            kept.push(h);
        }
        (kept, changed)
    };
    let (hs, hyper_changed) = prune_hyperedges(data.get("hyperedges").unwrap_or(&json!([])));
    // The hyperedges are written twice, top level and under
    // `graph.hyperedges`, and a load reads the nested slot: both are pruned.
    let nested = data["graph"].is_object() && data["graph"].get("hyperedges").is_some();
    let (nested_hs, nested_changed) = if nested {
        prune_hyperedges(&data["graph"]["hyperedges"])
    } else {
        (vec![], false)
    };
    if n == 0 && es.len() == ar(&data[key]).len() && !hyper_changed && !nested_changed {
        return Ok(0);
    }
    data["nodes"] = json!(ns);
    data[key] = json!(es);
    if data.get("hyperedges").is_some() {
        data["hyperedges"] = json!(hs);
    }
    if nested {
        data["graph"]["hyperedges"] = json!(nested_hs);
    }
    crate::export::backup_if_protected(
        graph.parent().unwrap_or(Path::new(".")),
        &mut build::Diagnostics::default(),
    );
    write_json_compact(graph, &data).map_err(crate::Error::from)?;
    Ok(n)
}
pub struct StageTimer {
    start: Instant,
    last: Instant,
    enabled: bool,
    cpu_start: f64,
    cpu_last: f64,
}
impl StageTimer {
    pub fn new(enabled: bool) -> Self {
        let start = Instant::now();
        let cpu = crate::profile::cpu_now();
        Self {
            start,
            last: start,
            enabled,
            cpu_start: cpu,
            cpu_last: cpu,
        }
    }
    pub fn mark(&mut self, name: &str, log: &mut Vec<String>) {
        let now = Instant::now();
        if self.enabled {
            log.push(format!(
                "[graphicle timing] {name}: {:.1}s",
                now.duration_since(self.last).as_secs_f64()
            ));
        }
        // GRAPHICLE_PROFILE=1: the same stage with its CPU time and memory.
        if crate::profile::enabled() {
            let cpu = crate::profile::cpu_now();
            crate::profile::report(
                &format!("stage.{name}"),
                now.duration_since(self.last).as_secs_f64(),
                cpu - self.cpu_last,
            );
            self.cpu_last = cpu;
        }
        self.last = now;
    }
    pub fn total(&self, log: &mut Vec<String>) {
        if self.enabled {
            log.push(format!(
                "[graphicle timing] total: {:.1}s",
                self.start.elapsed().as_secs_f64()
            ));
        }
        if crate::profile::enabled() {
            crate::profile::report(
                "stage.total",
                self.start.elapsed().as_secs_f64(),
                crate::profile::cpu_now() - self.cpu_start,
            );
        }
    }
}

/// `_placeholder_stale_sources` (Graphify 0.9.123, 01cbc526 + fa1cdecf,
/// refs #4160, #4161): stale graph sources that are placeholders a full
/// build keeps (an unresolved `import('left-pad')` node whose source_file
/// is the specifier), not deleted files. A path that produced located
/// nodes or any edge was a real file and is pruned. Otherwise it stays when
/// this run's AST pass emitted it again, or when manifest.json never listed
/// it and an edge from a file neither stale nor re-extracted points at it;
/// that last rule needs a manifest listing a current source. Paths compare
/// root-relative and NFC-normalized; non-string sources are skipped.
pub fn placeholder_stale_sources(
    graph: &Path,
    manifest: &Path,
    root: &Path,
    stale: &[String],
    emitted: &BTreeSet<String>,
    rebuilt: &[PathBuf],
) -> BTreeSet<String> {
    if stale.is_empty() {
        return BTreeSet::new();
    }
    let root = resolve(root);
    let Ok(data) = read_graph(graph) else {
        return BTreeSet::new();
    };
    if !data.is_object() {
        return BTreeSet::new();
    }
    let manifest = crate::fsutil::read_local(manifest)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let home = Home::of(&root);
    let rel = |value: &str| -> String {
        let p = Path::new(value);
        let full = if p.is_absolute() {
            p.to_path_buf()
        } else {
            root.join(p)
        };
        let text = match home.resolved(&full).strip_prefix(&root) {
            Ok(r) => r.to_string_lossy().replace('\\', "/"),
            Err(_) => value.to_string(),
        };
        paths::nfc(&text)
    };
    let source = |record: &Value| -> String {
        record
            .get("source_file")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let stale: BTreeSet<&str> = stale.iter().map(String::as_str).collect();
    let nodes: Vec<&Value> = ar(&data["nodes"])
        .iter()
        .filter(|n| !source(n).is_empty())
        .collect();
    let edge_list = if data.get("links").is_some() {
        &data["links"]
    } else {
        &data["edges"]
    };
    let edges: Vec<&Value> = ar(edge_list)
        .iter()
        .filter(|e| !source(e).is_empty())
        .collect();
    let mut owner: BTreeMap<String, String> = BTreeMap::new();
    let mut produced: BTreeSet<String> = BTreeSet::new();
    for n in &nodes {
        let s = source(n);
        if !stale.contains(s.as_str()) {
            continue;
        }
        if let Some(id) = n["id"].as_str() {
            owner.insert(id.to_string(), s.clone());
        }
        if build::truthy(&n["source_location"]) {
            produced.insert(s);
        }
    }
    for e in &edges {
        let s = source(e);
        if stale.contains(s.as_str()) {
            produced.insert(s);
        }
    }
    let emitted: BTreeSet<String> = emitted
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| rel(s))
        .collect();
    let mut keep: BTreeSet<String> = stale
        .iter()
        .filter(|s| emitted.contains(&rel(s)))
        .map(|s| s.to_string())
        .collect();
    let scanned: BTreeSet<String> = manifest
        .as_ref()
        .and_then(Value::as_object)
        .map(|m| m.keys().map(|k| rel(k)).collect())
        .unwrap_or_default();
    let live: BTreeSet<String> = nodes
        .iter()
        .map(|n| source(n))
        .filter(|s| !stale.contains(s.as_str()))
        .map(|s| rel(&s))
        .collect();
    if !scanned.is_disjoint(&live) {
        let rebuilt: BTreeSet<String> = rebuilt.iter().map(|p| rel(&p.to_string_lossy())).collect();
        for e in &edges {
            let s = source(e);
            if stale.contains(s.as_str()) || rebuilt.contains(&rel(&s)) {
                continue;
            }
            for endpoint in [&e["source"], &e["target"]] {
                let key = crate::python_compat::string(endpoint);
                if let Some(placeholder) = owner.get(&key)
                    && !scanned.contains(&rel(placeholder))
                {
                    keep.insert(placeholder.clone());
                }
            }
        }
    }
    keep.retain(|s| !produced.contains(s));
    keep
}
#[cfg(test)]
mod tests {
    use super::*;

    // Graphify 0.9.94 (#4672): the zero-node heal leaves a file declined by
    // design alone once its manifest row carries `ast_empty`.
    #[test]
    fn the_zero_node_heal_leaves_declined_files_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for (name, text) in [
            ("a.py", "x = 1\n"),
            ("b.py", "y = 2\n"),
            ("strings.yml", "greeting: hello\n"),
        ] {
            std::fs::write(root.join(name), text).unwrap();
        }
        let out = root.join("graphicle-out");
        std::fs::create_dir_all(&out).unwrap();
        let graph = out.join("graph.json");
        std::fs::write(
            &graph,
            r#"{"nodes":[{"id":"a","source_file":"a.py"}],"links":[]}"#,
        )
        .unwrap();
        let unchanged = ["a.py", "b.py", "strings.yml"]
            .iter()
            .map(|name| root.join(name).to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let manifest = out.join("manifest.json");
        let mut groups = Map::new();
        groups.insert("code".into(), json!(unchanged));
        crate::detect::save_manifest(
            &groups,
            &manifest,
            "ast",
            &crate::detect::ManifestOptions {
                root: Some(root.clone()),
                ast_empty: Some(vec![unchanged[2].clone()]),
                ..Default::default()
            },
        )
        .unwrap();
        // Without the manifest both zero-node files are re-queued.
        assert_eq!(
            zero_sources(&graph, &root, &unchanged, false, None),
            unchanged[1..].to_vec()
        );
        assert_eq!(
            zero_sources(&graph, &root, &unchanged, false, Some(&manifest)),
            vec![unchanged[1].clone()]
        );
    }
}
