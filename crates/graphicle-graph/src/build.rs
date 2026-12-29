// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/build.py
//! Native graph construction and conservative normalization of extraction output.
pub use crate::build_global::{distinct_repo_tags, prefix_graph_for_global, prune_repo_from_graph};
pub use crate::build_labels::is_file_node_label;
pub use crate::build_merge::{
    MergeOptions, REPLACED_SOURCES, build_merge, build_merge_owned, load_existing_graph,
    merge_raw_extraction,
};
pub use crate::build_normalize::*;
use crate::{
    Result,
    dedup::{self, DedupOptions, TiebreakClient},
    dedup_strings,
    extractors::{
        base,
        resolution::{is_python_stdlib_module, map_field, map_field_mut},
    },
    fsutil,
    graph::Graph,
    hyperedge_members, ids,
    python_compat::{self, scalar_key},
    record::{Attributes, EdgeItem, Properties, Record, item_field},
    validate,
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
};

pub const GENERIC_RELATIONS: &[&str] = &["references", "uses", "mentions"];
/// Relations whose undeclared target gets a typed external stub node so every
/// edge endpoint resolves (#2873). `calls` is deliberately absent: a call to an
/// external target survives only when its module was imported too, since the
/// import edge pre-mints the stub (#3793); a call to a never-imported target is
/// still dropped as a phantom (#3156).
pub const EXTERNAL_STUB_RELATIONS: &[&str] = &["imports", "imports_from", "re_exports"];
/// Membership of a type or file (0.9.83, #4256). On an undirected graph these
/// share a node pair with a `calls` edge in the opposite direction when a
/// member calls or constructs its owner; the membership edge wins that
/// collapse, so the member stays reachable from its type. Directed graphs
/// keep both, and same-direction `contains`/`method` vs `calls` is not ranked.
pub const STRUCTURAL_MEMBER_RELATIONS: &[&str] = &["method", "contains"];
/// `_MEMBER_USAGE_RELATIONS` (Graphify 0.9.114, #2391): what a member records
/// back to its owner that loses to the membership edge.
pub const MEMBER_USAGE_RELATIONS: &[&str] = &[
    "calls",
    "indirect_call",
    "instantiates",
    "uses_static_prop",
    "references_constant",
];
#[derive(Default, Debug, Serialize)]
pub struct Diagnostics {
    pub stdout: Vec<String>,
    pub stderr: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct BuildOptions {
    pub directed: bool,
    pub dedup: bool,
    pub dedup_llm_backend: Option<String>,
    pub root: Option<PathBuf>,
    pub protected_ids: BTreeSet<String>,
    /// Keep parallel edges with different relations between the same pair,
    /// keyed by relation. The parity default (`false`) folds them into one
    /// edge exactly as the Python `build_graph` does.
    pub multigraph: bool,
}
impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            directed: false,
            dedup: true,
            dedup_llm_backend: None,
            root: None,
            protected_ids: BTreeSet::new(),
            multigraph: false,
        }
    }
}
pub fn edge_datas<'a>(
    graph: &'a Graph,
    source: &Value,
    target: &Value,
) -> Result<Vec<&'a crate::record::Attributes>> {
    let edges = graph.edges_between(source, target);
    if edges.is_empty() {
        return Err(format!(
            "Missing graph edge {} → {}",
            python_compat::repr(source),
            python_compat::repr(target)
        )
        .into());
    }
    Ok(edges.into_iter().map(|e| &e.attributes).collect())
}
pub fn edge_data<'a>(
    graph: &'a Graph,
    source: &Value,
    target: &Value,
) -> Result<&'a crate::record::Attributes> {
    Ok(edge_datas(graph, source, target)?[0])
}
fn external_stub(nid: &str) -> Value {
    json!({"id":nid,"label":nid,"file_type":"concept","type":"external","external":true,"source_file":""})
}
pub fn mint_external_stub(graph: &mut Graph, nid: &str) -> Result<()> {
    if graph.node_index(&json!(nid)).is_none() {
        let mut attributes = external_stub(nid).as_object().unwrap().clone();
        attributes.shift_remove("id");
        graph.add_node(json!(nid), attributes)?;
    }
    Ok(())
}
pub fn mint_external_stubs_in_data(data: &mut Value) {
    let Some(nodes) = data["nodes"].as_array() else {
        return;
    };
    let links = data["links"]
        .as_array()
        .or_else(|| data["edges"].as_array());
    let Some(links) = links else {
        return;
    };
    let declared: BTreeSet<_> = nodes
        .iter()
        .filter(|n| n.is_object())
        .filter_map(|n| scalar_key(&n["id"]))
        .collect();
    let mut minted = BTreeSet::new();
    let mut additions = Vec::new();
    for edge in links {
        if !edge["relation"]
            .as_str()
            .is_some_and(|s| EXTERNAL_STUB_RELATIONS.contains(&s))
        {
            continue;
        }
        let Some(target) = edge["target"].as_str() else {
            continue;
        };
        if scalar_key(&edge["source"]).is_some_and(|k| declared.contains(&k))
            && !declared.contains(&scalar_key(&edge["target"]).unwrap())
            && minted.insert(target)
        {
            additions.push(external_stub(target));
        }
    }
    data["nodes"].as_array_mut().unwrap().extend(additions);
}
/// `finalize_raw_graph_endpoints` (0.9.80, #4189/#4181): apply
/// [`build_from_json`]'s endpoint rules to a raw (`--no-cluster`) graph. An
/// endpoint that differs from a declared id only by normalization, or that
/// names a declared node in an old-stem spelling ([`alias_index`], Graphify
/// 0.9.95, #4670), is repointed to it first; whatever still names an
/// undeclared node is external: an import of an external module gets its
/// typed stub, every other edge without two declared endpoints is dropped,
/// and a stub no edge or hyperedge references any more is dropped, as a fresh
/// build would not have it.
/// `[graphicle] WARNING` for edges dropped because they still had no
/// `relation` after alias folding (Graphify 0.9.97, #4809).
pub fn schema_invalid_edges_warning(dropped: usize) -> String {
    format!(
        "[graphicle] WARNING: dropped {dropped} schema-invalid edge(s) missing required field 'relation'."
    )
}
/// Returns the number of edges dropped for having no `relation` once their
/// aliases are folded (Graphify 0.9.97, #4809); the caller reports it with
/// [`schema_invalid_edges_warning`].
pub fn finalize_raw_graph_endpoints(data: &mut Value) -> usize {
    let key = if data.get("links").is_some_and(Value::is_array) {
        "links"
    } else {
        "edges"
    };
    if !data.get("nodes").is_some_and(Value::is_array)
        || !data.get(key).is_some_and(Value::is_array)
    {
        return 0;
    }
    // Fold the edge aliases as build_from_json does before validation, so
    // the relation check below sees `type`/`label` spellings (#4809).
    for edge in data[key].as_array_mut().unwrap().iter_mut() {
        crate::build_normalize::fold_edge_aliases(edge);
    }
    let declared_ids = |data: &Value| {
        data["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n.as_object()?.get("id")?.as_str())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let mut declared = declared_ids(&*data);
    declared.sort();
    declared.dedup();
    // A carried-over external stub is the last resort, as in
    // build_from_json (Graphify 0.9.127, #5723): a cold build has no such
    // node and resolves through the aliases.
    let stub_ids: std::collections::HashSet<String> = data["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| crate::build_normalize::is_external_stub(n))
        .filter_map(|n| n.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    let mut stub_sorted = stub_ids.iter().cloned().collect::<Vec<_>>();
    stub_sorted.sort();
    let stub_norm: FxHashMap<String, String> = stub_sorted
        .into_iter()
        .map(|nid| (ids::normalize_id(&nid), nid))
        .collect();
    // Two ids with one normalized spelling: the later in sorted order wins,
    // the same stable choice build_from_json makes (the reference iterates a set).
    // A stylesheet reference is never a normalized spelling of another id
    // (Graphify 0.9.126, 40d48bc1).
    let norm_to_id: FxHashMap<String, String> = declared
        .iter()
        .filter(|nid| {
            !nid.starts_with(ids::STYLESHEET_REFERENCE_PREFIX) && !stub_ids.contains(*nid)
        })
        .map(|nid| (ids::normalize_id(nid), nid.clone()))
        .collect();
    // Only fills gaps: never overrides a real node id.
    let index = alias_index(
        data["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| {
                let node = n.as_object()?;
                Some((node.get("id")?.as_str()?, node))
            }),
    );
    // Kept apart from norm_to_id and gated on language family, as the
    // clustered build does (Graphify 0.9.101, #4941).
    let alias_to_id: FxHashMap<String, String> = index;
    // File nodes (labelled with their source file's name), which a call
    // never reaches through the alias index (Graphify 0.9.114, #5253).
    let node_is_file: std::collections::HashSet<String> = data["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| is_file_node(n.get("label"), n.get("source_file")))
        .filter_map(|n| n.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    let node_files: FxHashMap<String, Value> = data["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| {
            let node = n.as_object()?;
            Some((
                node.get("id")?.as_str()?.to_owned(),
                node.get("source_file").cloned().unwrap_or(Value::Null),
            ))
        })
        .collect();
    let declared: std::collections::HashSet<String> = declared.into_iter().collect();
    // Repoint every endpoint that has a canonical form before stubbing, so an
    // import that names a real file is not frozen onto a stub minted for its
    // unresolved spelling.
    for object in data[key]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .filter_map(Value::as_object_mut)
    {
        for (primary, alias) in [("source", "from"), ("target", "to")] {
            let field = if object.contains_key(primary) {
                primary
            } else {
                alias
            };
            let Some(endpoint) = object.get(field).and_then(Value::as_str) else {
                continue;
            };
            if declared.contains(endpoint) && !stub_ids.contains(endpoint) {
                continue;
            }
            // The asset identity is kept for external stubbing (Graphify
            // 0.9.126, 40d48bc1).
            if primary == "target" && endpoint.starts_with(ids::STYLESHEET_REFERENCE_PREFIX) {
                continue;
            }
            let norm = ids::normalize_id(endpoint);
            let std_include = primary == "target" && is_std_angle_include(object.get("metadata"));
            let call = matches!(
                object.get("relation").and_then(Value::as_str),
                Some("calls" | "indirect_call")
            );
            let canonical = norm_to_id.get(&norm).cloned().or_else(|| {
                alias_to_id
                    .get(&norm)
                    .filter(|_| !std_include)
                    .filter(|target| {
                        alias_lang_compatible(object.get("source_file"), node_files.get(*target))
                    })
                    // A call never lands on a file node through the alias
                    // index (Graphify 0.9.114, #5253).
                    .filter(|target| !(call && node_is_file.contains(target.as_str())))
                    .cloned()
            });
            let canonical = canonical.or_else(|| stub_norm.get(&norm).cloned());
            if let Some(canonical) = canonical {
                object.insert(field.into(), json!(canonical));
            }
        }
    }
    mint_external_stubs_in_data(data);
    let declared: std::collections::HashSet<String> = declared_ids(&*data).into_iter().collect();
    let mut referenced = BTreeSet::new();
    let links = std::mem::take(data[key].as_array_mut().unwrap());
    let mut kept = Vec::with_capacity(links.len());
    let mut dropped_schema_edges = 0usize;
    for mut edge in links {
        let Some(object) = edge.as_object_mut() else {
            kept.push(edge);
            continue;
        };
        if !object.contains_key("relation") {
            dropped_schema_edges += 1;
            continue;
        }
        let mut attached = true;
        for (primary, alias) in [("source", "from"), ("target", "to")] {
            let field = if object.contains_key(primary) {
                primary
            } else {
                alias
            };
            match object.get(field).and_then(Value::as_str) {
                Some(endpoint) if declared.contains(endpoint) => {}
                Some(endpoint) => match norm_to_id.get(&ids::normalize_id(endpoint)) {
                    Some(canonical) => {
                        object.insert(field.into(), json!(canonical));
                    }
                    None => {
                        attached = false;
                        break;
                    }
                },
                None => {
                    attached = false;
                    break;
                }
            }
        }
        if attached {
            for (primary, alias) in [("source", "from"), ("target", "to")] {
                let endpoint = object.get(primary).or_else(|| object.get(alias));
                if let Some(key) = scalar_key(endpoint.unwrap_or(&Value::Null)) {
                    referenced.insert(key);
                }
            }
            kept.push(edge);
        }
    }
    data[key] = Value::Array(kept);
    for hyperedge in data
        .get("hyperedges")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
    {
        let members = hyperedge
            .get("nodes")
            .or_else(|| hyperedge.get("members"))
            .or_else(|| hyperedge.get("node_ids"));
        for member in members
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            referenced.insert(python_compat::ScalarKey::Text(member.to_owned()));
        }
    }
    if let Some(nodes) = data["nodes"].as_array_mut() {
        nodes.retain(|n| {
            !is_external_stub(n)
                || scalar_key(n.get("id").unwrap_or(&Value::Null))
                    .is_some_and(|id| referenced.contains(&id))
        });
    }
    dropped_schema_edges
}
/// `_alias_lang_compatible` (Graphify 0.9.101, #4941): an old-stem alias
/// binds an edge endpoint unless the edge's own file and the alias target's
/// file are both in a known, different language family. The alias index
/// only guards two same-stem files of one language; a Dart `PunchType`
/// reference must not bind to an unrelated `PunchType.java`.
/// Whether a node is a file node: labelled with its source file's name.
fn is_file_node(label: Option<&Value>, source_file: Option<&Value>) -> bool {
    let Some(sf) = source_file
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    Path::new(sf)
        .file_name()
        .is_some_and(|name| label.and_then(Value::as_str) == Some(&*name.to_string_lossy()))
}
/// `_is_std_angle_include` (Graphify 0.9.112, #5218): an include edge
/// written as `<name>` where `name` is a C/C++ standard header. Its bare-stem
/// target stays an external stub instead of binding through the alias index
/// to a same-named project header, as the Python stdlib guard does (#4261).
pub fn is_std_angle_include(metadata: Option<&Value>) -> bool {
    let Some(md) = metadata.and_then(Value::as_object) else {
        return false;
    };
    if md.get("include_kind").and_then(Value::as_str) != Some("angle") {
        return false;
    }
    md.get("raw_include")
        .and_then(Value::as_str)
        .is_some_and(|raw| C_STANDARD_INCLUDE_NAMES.contains(&raw.trim()))
}
/// C and C++ standard library header names as written in an angle include
/// (`C_STANDARD_INCLUDE_NAMES`, Graphify 0.9.112).
const C_STANDARD_INCLUDE_NAMES: &[&str] = &[
    "assert.h",
    "complex.h",
    "ctype.h",
    "errno.h",
    "fenv.h",
    "float.h",
    "inttypes.h",
    "iso646.h",
    "limits.h",
    "locale.h",
    "math.h",
    "setjmp.h",
    "signal.h",
    "stdalign.h",
    "stdarg.h",
    "stdatomic.h",
    "stdbit.h",
    "stdbool.h",
    "stdckdint.h",
    "stddef.h",
    "stdint.h",
    "stdio.h",
    "stdlib.h",
    "stdnoreturn.h",
    "string.h",
    "tgmath.h",
    "threads.h",
    "time.h",
    "uchar.h",
    "wchar.h",
    "wctype.h",
    "algorithm",
    "any",
    "array",
    "atomic",
    "barrier",
    "bit",
    "bitset",
    "charconv",
    "chrono",
    "codecvt",
    "compare",
    "complex",
    "concepts",
    "condition_variable",
    "coroutine",
    "debugging",
    "deque",
    "exception",
    "execution",
    "expected",
    "filesystem",
    "flat_map",
    "flat_set",
    "format",
    "forward_list",
    "fstream",
    "functional",
    "future",
    "generator",
    "hazard_pointer",
    "initializer_list",
    "inplace_vector",
    "iomanip",
    "ios",
    "iosfwd",
    "iostream",
    "istream",
    "iterator",
    "latch",
    "limits",
    "linalg",
    "list",
    "locale",
    "map",
    "mdspan",
    "memory",
    "memory_resource",
    "mutex",
    "new",
    "numbers",
    "numeric",
    "optional",
    "ostream",
    "print",
    "queue",
    "random",
    "ranges",
    "ratio",
    "rcu",
    "regex",
    "scoped_allocator",
    "semaphore",
    "set",
    "shared_mutex",
    "simd",
    "source_location",
    "span",
    "spanstream",
    "sstream",
    "stack",
    "stacktrace",
    "stdexcept",
    "stdfloat",
    "stop_token",
    "streambuf",
    "string",
    "string_view",
    "strstream",
    "syncstream",
    "system_error",
    "text_encoding",
    "thread",
    "tuple",
    "type_traits",
    "typeindex",
    "typeinfo",
    "unordered_map",
    "unordered_set",
    "utility",
    "valarray",
    "variant",
    "vector",
    "version",
    "cassert",
    "ccomplex",
    "cctype",
    "cerrno",
    "cfenv",
    "cfloat",
    "cinttypes",
    "ciso646",
    "climits",
    "clocale",
    "cmath",
    "csetjmp",
    "csignal",
    "cstdalign",
    "cstdarg",
    "cstdbool",
    "cstddef",
    "cstdint",
    "cstdio",
    "cstdlib",
    "cstring",
    "ctgmath",
    "ctime",
    "cuchar",
    "cwchar",
    "cwctype",
];
pub fn alias_lang_compatible(
    edge_source_file: Option<&Value>,
    alias_source_file: Option<&Value>,
) -> bool {
    let family = |value: Option<&Value>| {
        value
            .filter(|v| truthy(v))
            .and_then(|v| crate::extract_merge::family(&python_compat::string(v)))
    };
    match (family(edge_source_file), family(alias_source_file)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}
/// The normalized method name of an AST `.name()` label (#3705).
fn method_name(label: &str) -> String {
    let stem = label.strip_prefix('.').unwrap_or(label);
    ids::make_id([stem.strip_suffix("()").unwrap_or(stem)])
}
/// `_alias_index` (Graphify 0.9.95, #4670): every old-stem spelling of a
/// node mapped to that node's id. A file's pre-migration node id was keyed on
/// its stem (`Kit/Event/ToolEvent.h` was `toolevent`, now
/// `kit_event_toolevent`, #1504/#1509), so each node registers its old-stem
/// forms, normalized and raw. An alias is committed only when exactly one
/// node claims it: `ping.h` and `ping.php` in different folders both alias
/// to `ping`. A Python module whose bare stem is a stdlib name
/// (`scripts/logging.py`) never claims the bare-stem alias (0.9.84, #4261).
/// Shared by the clustered build and [`finalize_raw_graph_endpoints`].
fn alias_index<'a, P: Properties + 'a>(
    nodes: impl IntoIterator<Item = (&'a str, &'a P)>,
) -> FxHashMap<String, String> {
    let mut aliases = FxHashMap::<String, BTreeSet<String>>::default();
    // A file's stem id, name and former stems, derived once per file rather
    // than for each of its nodes.
    let mut files = HashMap::<String, (String, String, Vec<String>, bool)>::new();
    for (nid, attributes) in nodes {
        let Some(sf) = attributes.get("source_file").filter(|v| truthy(v)) else {
            continue;
        };
        let sf = python_compat::string(sf);
        if crate::paths::is_absolute_any_platform(Some(&sf)) {
            continue;
        }
        let (stem, file_name, olds, py_stdlib_stem) = files.entry(sf).or_insert_with_key(|sf| {
            let rel = Path::new(sf);
            let name = rel
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            // The directory-scoped alias ("scripts_logging") is still registered.
            let py_stdlib_stem =
                matches!(crate::detect_types::suffix(rel).as_str(), ".py" | ".pyi")
                    && is_python_stdlib_module(&ids::make_id([crate::detect_types::stem(&name)]));
            (
                ids::make_id([base::file_stem(rel)]),
                name,
                old_file_stems(rel),
                py_stdlib_stem,
            )
        });
        if stem.is_empty() {
            continue;
        }
        let py_stdlib_stem = *py_stdlib_stem;
        let stem = &*stem;
        let normalized_id = ids::normalize_id(nid);
        let suffix = if value_string(attributes, "label") == *file_name {
            ""
        } else {
            normalized_id.strip_prefix(stem).unwrap_or("")
        };
        for old in olds.iter() {
            if old == stem || (py_stdlib_stem && is_python_stdlib_module(old)) {
                continue;
            }
            let alias = format!("{old}{suffix}");
            aliases
                .entry(ids::normalize_id(&alias))
                .or_default()
                .insert(nid.into());
            aliases.entry(alias).or_default().insert(nid.into());
        }
        if attributes.get("_origin").is_some_and(|v| v == "ast") {
            let label = value_string(attributes, "label");
            // A persisted C# method label carries its owner (Graphify 0.9.98,
            // #4883): the alias is made from the bare `.Name()` form.
            let label = crate::extractors::csharp::bare_csharp_method_label(
                &json!(label.trim_matches(dedup_strings::whitespace)),
                attributes.get("source_file").unwrap_or(&Value::Null),
            )
            .unwrap_or(label);
            if label.starts_with('.') {
                // #3705: `<file_stem>_<method>` alias for AST `.name()` nodes.
                let m_alias = format!(
                    "{stem}_{}",
                    method_name(label.trim_matches(dedup_strings::whitespace))
                );
                if normalized_id != ids::normalize_id(&m_alias) {
                    aliases
                        .entry(ids::normalize_id(&m_alias))
                        .or_default()
                        .insert(nid.into());
                    aliases.entry(m_alias).or_default().insert(nid.into());
                }
            }
        }
    }
    aliases
        .into_iter()
        .filter(|(_, candidates)| candidates.len() == 1)
        .map(|(alias, candidates)| (alias, candidates.into_iter().next().unwrap()))
        .collect()
}
/// `has_parallel_links` (Graphify 0.9.92, #4500): whether two link records
/// share their endpoints, as an unordered pair when `directed` is false. Keeps
/// a serialized `multigraph` flag consistent with the links stored: readers
/// that honour the flag otherwise collapse the parallel edges on load.
pub fn has_parallel_links<'a>(links: impl IntoIterator<Item = &'a Value>, directed: bool) -> bool {
    let mut seen = BTreeSet::new();
    for link in links.into_iter().filter_map(Value::as_object) {
        let endpoint = |k: &str| scalar_key(link.get(k).unwrap_or(&Value::Null));
        let (Some(source), Some(target)) = (endpoint("source"), endpoint("target")) else {
            continue;
        };
        let pair = if directed || source <= target {
            (source, target)
        } else {
            (target, source)
        };
        if !seen.insert(pair) {
            return true;
        }
    }
    false
}
/// The load-time repair of the MCP loader (`_load_graph`, Graphify 0.9.92,
/// #4500), for every reader of a saved graph.json: a document whose `links`
/// hold two records on one pair is read as a multigraph, whatever its
/// `multigraph` flag says. Writers before 0.9.92 restored such links with the
/// flag `false`, so without this a file read the same links collapsed or kept
/// depending on the release that wrote it. Pairs compare as the document's
/// `directed` flag says; readers that force `directed` set it first.
pub fn mark_parallel_links(data: &mut Value) {
    let directed = data
        .get("directed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if data
        .get("links")
        .and_then(Value::as_array)
        .is_some_and(|links| has_parallel_links(links, directed))
    {
        data["multigraph"] = json!(true);
    }
}
/// `_fold_type_only` for a stored edge and an incoming one ([`execution_wins`]).
fn fold_type_only<R: Record>(prior: &mut Attributes, incoming: &mut R) {
    if prior.get("type_only").is_some_and(truthy) != incoming.get("type_only").is_some_and(truthy) {
        prior.shift_remove("type_only");
        incoming.take_key("type_only");
    }
}
pub fn disambiguate_file_node_labels(graph: &mut Graph) {
    let items: Vec<_> = graph
        .nodes
        .iter()
        .map(|n| {
            (
                n.id.clone(),
                n.attributes.get("label").cloned().unwrap_or(Value::Null),
                n.attributes
                    .get("source_file")
                    .cloned()
                    .unwrap_or(Value::Null),
            )
        })
        .collect();
    for (id, label) in file_label_reassignments(&items) {
        if let Some(i) = graph.node_index(&id) {
            graph.nodes[i]
                .attributes
                .insert("label".into(), json!(label));
        }
    }
}
/// `_qualify_csharp_method_labels` (Graphify 0.9.98, #4883): each C# method
/// node gets an `Owner.Name()` display label from the source of its `method`
/// edge. Ids and edges are never changed; an undirected graph's owner side
/// is the edge's recorded `_src`/`_tgt`; a method with zero or several owners
/// keeps its bare label. Idempotent.
pub fn qualify_csharp_method_labels(graph: &mut Graph) {
    use crate::extractors::csharp::{csharp_method_label_reassignments, is_cs_file};
    let id_of = |i: usize| graph.nodes[i].id.as_str().map(str::to_owned);
    let method_edges: Vec<(String, String)> = graph
        .iter_edges()
        .filter(|(_, _, e)| e.attributes.get_str("relation") == Some("method"))
        .filter_map(|(s, t, e)| {
            let end = |key: &str, i: usize| {
                e.attributes
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| id_of(i))
            };
            Some((end("_src", s)?, end("_tgt", t)?))
        })
        .collect();
    if method_edges.is_empty() {
        return;
    }
    // Only C# nodes can be an owner or a method (`is_cs_file`).
    let cs_nodes: Vec<(String, Value)> = graph
        .nodes
        .iter()
        .filter_map(|n| {
            let source_file = n.attributes.get("source_file")?;
            if !is_cs_file(source_file) {
                return None;
            }
            let id = n.id.as_str()?.to_owned();
            let label = n.attributes.get("label").cloned().unwrap_or(Value::Null);
            Some((id, json!({"label": label, "source_file": source_file})))
        })
        .collect();
    let reassigned = csharp_method_label_reassignments(
        cs_nodes.iter().map(|(id, attrs)| (id.as_str(), attrs)),
        method_edges.iter().map(|(s, t)| (s.as_str(), t.as_str())),
    );
    for (id, label) in reassigned {
        if let Some(i) = graph.node_index(&json!(id)) {
            graph.nodes[i]
                .attributes
                .insert("label".into(), json!(label));
        }
    }
}
fn family(extension: &str) -> Option<&'static str> {
    Some(match extension {
        ".py" | ".pyi" => "py",
        ".js" | ".mjs" | ".cjs" | ".jsx" | ".ts" | ".tsx" | ".mts" | ".cts" => "js",
        ".go" => "go",
        ".rs" => "rs",
        ".java" | ".kt" | ".scala" | ".groovy" => "jvm",
        ".c" | ".h" | ".cc" | ".cpp" | ".hpp" | ".cxx" | ".hh" | ".hxx" | ".cu" | ".cuh"
        | ".metal" | ".m" | ".mm" | ".ino" => "c",
        ".rb" | ".rake" => "rb",
        ".php" => "php",
        ".cs" => "cs",
        ".swift" => "swift",
        ".lua" => "lua",
        // Every other extension extraction knows (Graphify 0.9.112,
        // #5247): without a family the cross-language guard never fires.
        ".vue" | ".svelte" | ".astro" | ".ejs" => "js",
        ".kts" | ".gradle" => "jvm",
        ".vb" | ".razor" | ".cshtml" | ".xaml" => "cs",
        ".phtml" | ".php3" | ".php4" | ".php5" | ".php7" | ".phps" => "php",
        ".luau" => "lua",
        ".cbl" | ".cob" | ".cobol" | ".cpy" => "cobol",
        ".liquid" => "liquid",
        ".r" => "r",
        ".sol" => "solidity",
        ".erl" | ".hrl" | ".escript" => "erlang",
        ".zig" => "zig",
        ".ex" | ".exs" => "elixir",
        ".jl" => "julia",
        ".dart" => "dart",
        ".sql" => "sql",
        ".sh" | ".bash" => "shell",
        ".ps1" | ".psm1" | ".psd1" => "powershell",
        _ => return None,
    })
}
fn normalized_file_type(value: &Value) -> Result<Value> {
    if value.is_null() || value.as_str() == Some("") {
        return Ok(json!("concept"));
    }
    // A structured file_type from a drifting model pass folds to concept
    // (Graphify 0.9.105, #5086, #5088).
    let Some(ft) = value.as_str() else {
        return Ok(json!("concept"));
    };
    if validate::VALID_FILE_TYPES.contains(&ft) {
        return Ok(value.clone());
    }
    Ok(json!(match ft {
        "markdown" | "text" => "document",
        "tool" | "library" => "code",
        _ => "concept",
    }))
}
fn numeric_field(value: &Value) -> f64 {
    let number = match value {
        Value::Number(v) => v.as_f64(),
        Value::Bool(v) => Some(u8::from(*v) as f64),
        Value::String(s) => {
            let s: String = s
                .trim_matches(dedup_strings::whitespace)
                .chars()
                .map(|c| {
                    let ranges = crate::decimal_data::DECIMAL;
                    let i = ranges.partition_point(|&(lo, _)| lo <= c as u32);
                    if i > 0 && c as u32 <= ranges[i - 1].1 {
                        char::from_u32('0' as u32 + (c as u32 - ranges[i - 1].0) % 10).unwrap()
                    } else {
                        c
                    }
                })
                .collect();
            let bytes = s.as_bytes();
            if bytes.iter().enumerate().any(|(i, &b)| {
                b == b'_'
                    && (i == 0
                        || i + 1 == bytes.len()
                        || !bytes[i - 1].is_ascii_digit()
                        || !bytes[i + 1].is_ascii_digit())
            }) {
                None
            } else {
                s.replace('_', "").parse::<f64>().ok()
            }
        }
        _ => None,
    };
    number.filter(|n| n.is_finite() && *n >= 0.0).unwrap_or(1.0)
}
fn value_string(attributes: &impl crate::record::Properties, key: &str) -> String {
    attributes
        .get(key)
        .map(python_compat::string)
        .unwrap_or_default()
}
fn remap_extraction<R: Record, E: EdgeItem<Record = R>>(
    extraction: &mut Value,
    edges: &mut Vec<E>,
    remap: &BTreeMap<String, String>,
    remove_nodes: bool,
) {
    if remap.is_empty() {
        return;
    }
    if let Some(nodes) = extraction.get_mut("nodes").and_then(Value::as_array_mut) {
        if remove_nodes {
            nodes.retain(|n| !n["id"].as_str().is_some_and(|s| remap.contains_key(s)));
        } else {
            for node in nodes {
                if let Some(new) = node["id"].as_str().and_then(|s| remap.get(s)) {
                    node["id"] = json!(new);
                }
            }
        }
    }
    edges.retain_mut(|e| {
        let Some(e) = e.record_mut() else {
            return true;
        };
        let mut changed = false;
        for field in ["source", "target"] {
            if let Some(new) = e
                .get(field)
                .and_then(Value::as_str)
                .and_then(|s| remap.get(s))
            {
                e.put(field, json!(new));
                changed = true;
            }
        }
        let null = &Value::Null;
        !(remove_nodes
            && changed
            && e.get("source").unwrap_or(null) == e.get("target").unwrap_or(null))
    });
    for he in extraction
        .get_mut("hyperedges")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        for member in he
            .get_mut("nodes")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if let Some(new) = member.as_str().and_then(|s| remap.get(s)) {
                *member = json!(new);
            }
        }
    }
}
/// Whether a new edge with the same relation as `old` should be dropped:
/// lower confidence rank, or equal rank while losing a source location or a
/// lower confidence score.
/// The fields that say how sure the graph is of an edge and where that came
/// from. When two edges with one relation collapse, the loser's copy of these
/// is folded into the winner's `also_seen` list (Graphify 0.9.98, #4881).
pub const EVIDENCE_KEYS: [&str; 4] = [
    "confidence",
    "confidence_score",
    "source_file",
    "source_location",
];
/// `_evidence`: the provenance fields of one edge or `also_seen` entry,
/// scalars only, a `confidence_score` as a finite float.
fn evidence(attrs: &(impl crate::record::Properties + ?Sized)) -> Map<String, Value> {
    let mut out = Map::new();
    for key in EVIDENCE_KEYS {
        let Some(value) = attrs.get(key) else {
            continue;
        };
        if value.is_boolean() || value.is_null() || value.as_str() == Some("") {
            continue;
        }
        if key == "confidence_score" {
            let score = match value {
                Value::Number(n) => n.as_f64(),
                Value::String(s) => s.trim().parse::<f64>().ok(),
                _ => None,
            };
            match score.filter(|s| s.is_finite()) {
                Some(score) => {
                    out.insert(key.into(), json!(score));
                }
                None => continue,
            }
        } else if value.is_string() || value.is_number() {
            out.insert(key.into(), value.clone());
        }
    }
    out
}
/// `_evidence_sort_key`: weakest first, by confidence tier, then score.
fn evidence_order(a: &Map<String, Value>, b: &Map<String, Value>) -> std::cmp::Ordering {
    let rank = |ev: &Map<String, Value>| match ev.get("confidence").and_then(Value::as_str) {
        Some("EXTRACTED") => 3,
        Some("INFERRED") => 2,
        Some("AMBIGUOUS") => 1,
        _ => 0,
    };
    let score = |ev: &Map<String, Value>| ev.get("confidence_score").and_then(Value::as_f64);
    fn text<'a>(ev: &'a Map<String, Value>, k: &str) -> std::borrow::Cow<'a, str> {
        match ev.get(k) {
            Some(Value::String(s)) => s.as_str().into(),
            Some(v) => python_compat::string(v).into(),
            None => "".into(),
        }
    }
    rank(a)
        .cmp(&rank(b))
        .then_with(|| score(a).is_none().cmp(&score(b).is_none()))
        .then_with(|| {
            score(a)
                .unwrap_or(0.0)
                .partial_cmp(&score(b).unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .then_with(|| text(a, "source_file").cmp(&text(b, "source_file")))
        .then_with(|| text(a, "source_location").cmp(&text(b, "source_location")))
}
/// `edge_evidence`: every provenance record an edge carries, its own first,
/// then each `also_seen` entry (Graphify 0.9.98, #4881).
pub fn edge_evidence(d: &dyn crate::record::Properties) -> Vec<&dyn crate::record::Properties> {
    let mut out: Vec<&dyn crate::record::Properties> = vec![d];
    if let Some(also) = d.get("also_seen").and_then(Value::as_array) {
        out.extend(
            also.iter()
                .filter_map(Value::as_object)
                .map(|m| m as &dyn crate::record::Properties),
        );
    }
    out
}
/// `edge_lines` (Graphify 0.9.122, 87ee523d): every line of an edge's own
/// file where it was seen, ascending: `source_location` plus `also_seen`
/// entries of the same file.
pub fn edge_lines(d: &dyn crate::record::Properties) -> Vec<u64> {
    let own = d.get("source_file").and_then(Value::as_str).unwrap_or("");
    let mut lines = BTreeSet::new();
    for (i, ev) in edge_evidence(d).into_iter().enumerate() {
        let file = ev.get("source_file").and_then(Value::as_str);
        if i > 0 && file.is_some_and(|f| !f.is_empty() && f != own) {
            continue;
        }
        let location = ev
            .get("source_location")
            .map(python_compat::string)
            .unwrap_or_default();
        if let Some(digits) = location.strip_prefix('L')
            && !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
            && let Ok(n) = digits.parse()
        {
            lines.insert(n);
        }
    }
    lines.into_iter().collect()
}
/// A hash of an [`evidence`] record: strings and scores by value, so equal
/// records hash alike; unequal ones that collide are told apart by comparing.
fn evidence_hash(ev: &Map<String, Value>) -> u64 {
    use std::hash::Hasher;
    let mut hasher = rustc_hash::FxHasher::default();
    for value in ev.values() {
        match value {
            Value::String(s) => hasher.write(s.as_bytes()),
            Value::Number(n) => hasher.write_u64(n.as_f64().unwrap_or(0.0).to_bits()),
            _ => {}
        }
    }
    hasher.finish()
}
/// `_fold_also_seen`: record `loser`'s provenance on `winner` when the two
/// collapse (#4881). Entries that repeat the winner's own provenance, or each
/// other, are dropped, so re-reading a written graph.json is idempotent.
pub(crate) fn fold_also_seen<R: crate::record::Record>(
    winner: &mut R,
    loser: &dyn crate::record::Properties,
) {
    fold_all_seen(winner, &[loser]);
}
/// [`fold_also_seen`] of several losers at once: the list is deduplicated
/// and sorted, so the result is that of folding them one by one.
pub(crate) fn fold_all_seen<R: crate::record::Record>(
    winner: &mut R,
    losers: &[&dyn crate::record::Properties],
) {
    let own = evidence(&*winner);
    let subset = |ev: &Map<String, Value>| ev.iter().all(|(k, v)| own.get(k) == Some(v));
    let mut kept: Vec<Map<String, Value>> = Vec::new();
    // The kept records by a hash of their fields: a repeated call folds one
    // more place into a list that may hold thousands.
    let mut seen: FxHashMap<u64, Vec<usize>> = FxHashMap::default();
    let mut consider = |ev: Map<String, Value>| {
        if ev.is_empty() || subset(&ev) {
            return;
        }
        let same = seen.entry(evidence_hash(&ev)).or_default();
        if !same.iter().any(|i| kept[*i] == ev) {
            same.push(kept.len());
            kept.push(ev);
        }
    };
    for raw in edge_evidence(&*winner).into_iter().skip(1) {
        consider(evidence(raw));
    }
    for loser in losers {
        for raw in edge_evidence(*loser) {
            consider(evidence(raw));
        }
    }
    if kept.is_empty() {
        winner.take_key("also_seen");
    } else {
        kept.sort_by(evidence_order);
        winner.put(
            "also_seen",
            Value::Array(kept.into_iter().map(Value::Object).collect()),
        );
    }
}
/// The `also_seen` list of an edge that is met again and again while the graph
/// is built, a function called thousands of times in one file, kept beside
/// the graph and written back once ([`Repeats::finish`]). [`fold_also_seen`]
/// reads and sorts the whole list for every repeat; the result is the same.
///
/// Only records of one shape are kept so ([`plain_evidence`]): then a record
/// repeats the edge's own provenance only when it equals it, and no two of
/// them share a place in the order.
struct Repeats {
    /// The edge, and the relation of its repeats.
    pair: (usize, usize),
    relation: String,
    /// The fields every record has ([`evidence_shape`]).
    shape: u8,
    /// The records, by a hash of their fields.
    records: FxHashMap<u64, Vec<Map<String, Value>>>,
}
/// How many entries `also_seen` must hold for its edge to get [`Repeats`]:
/// shorter lists are folded one repeat at a time.
#[cfg(not(test))]
fn repeats_from() -> usize {
    32
}
#[cfg(test)]
thread_local! {
    static REPEATS_FROM: std::cell::Cell<usize> = const { std::cell::Cell::new(32) };
}
#[cfg(test)]
fn repeats_from() -> usize {
    REPEATS_FROM.with(std::cell::Cell::get)
}
/// Which of [`EVIDENCE_KEYS`] a record has.
fn evidence_shape(record: &Map<String, Value>) -> u8 {
    EVIDENCE_KEYS
        .iter()
        .enumerate()
        .fold(0, |shape, (bit, key)| {
            shape | u8::from(record.contains_key(*key)) << bit
        })
}
/// The [`evidence`] of `attrs` when [`evidence_order`] tells it from every
/// other record of its shape: a known confidence, and a file and a line that
/// are texts.
fn plain_evidence(attrs: &(impl crate::record::Properties + ?Sized)) -> Option<Map<String, Value>> {
    let record = evidence(attrs);
    let plain = record.iter().all(|(key, value)| match key.as_str() {
        "confidence" => matches!(value.as_str(), Some("EXTRACTED" | "INFERRED" | "AMBIGUOUS")),
        "confidence_score" => value
            .as_f64()
            .is_some_and(|score| score != 0.0 || score.is_sign_positive()),
        _ => value.is_string(),
    });
    (plain && !record.is_empty()).then_some(record)
}
impl Repeats {
    /// The list of the stored edge `old`, when it is long and `attrs`, met
    /// after it, can join it.
    fn of(
        pair: (usize, usize),
        relation: &str,
        old: &crate::record::Attributes,
        attrs: &(impl crate::record::Properties + ?Sized),
    ) -> Option<Self> {
        let list = old.get("also_seen").and_then(Value::as_array)?;
        if list.len() < repeats_from() {
            return None;
        }
        let own = plain_evidence(old)?;
        let mut repeats = Self {
            pair,
            relation: relation.to_string(),
            shape: evidence_shape(&own),
            records: FxHashMap::default(),
        };
        for entry in list {
            let entry = entry.as_object()?;
            let record = plain_evidence(entry)?;
            if record != *entry || record == own || !repeats.fits(&record) {
                return None;
            }
            repeats.add(record);
        }
        repeats.accepts(pair, relation, attrs).then_some(repeats)
    }
    fn fits(&self, record: &Map<String, Value>) -> bool {
        evidence_shape(record) == self.shape
    }
    /// Whether the edge `attrs` between `pair` is a repeat this list takes.
    fn accepts(
        &self,
        pair: (usize, usize),
        relation: &str,
        attrs: &(impl crate::record::Properties + ?Sized),
    ) -> bool {
        self.pair == pair
            && self.relation == relation
            && attrs.get("also_seen").is_none()
            && plain_evidence(attrs).is_some_and(|record| self.fits(&record))
    }
    fn add(&mut self, record: Map<String, Value>) {
        let same = self.records.entry(evidence_hash(&record)).or_default();
        if !same.contains(&record) {
            same.push(record);
        }
    }
    /// The accepted edge `winner` takes the place of `loser` or keeps it
    /// against `loser`: what [`fold_also_seen`] of the two would do.
    fn fold(
        &mut self,
        winner: &(impl crate::record::Properties + ?Sized),
        loser: &(impl crate::record::Properties + ?Sized),
    ) {
        let own = evidence(winner);
        let hash = evidence_hash(&own);
        if let Some(same) = self.records.get_mut(&hash) {
            same.retain(|record| *record != own);
        }
        let record = evidence(loser);
        if record != own {
            self.add(record);
        }
    }
    /// Write the list back to its edge.
    fn finish(self, graph: &mut Graph) {
        let mut records: Vec<_> = self.records.into_values().flatten().collect();
        records.sort_by(evidence_order);
        let (source, target) = (
            graph.nodes[self.pair.0].id.clone(),
            graph.nodes[self.pair.1].id.clone(),
        );
        if let Some(edge) = graph.edge_attributes_mut(&source, &target, None) {
            edge.put(
                "also_seen",
                Value::Array(records.into_iter().map(Value::Object).collect()),
            );
        }
    }
}
/// [`fold_also_seen`] of the other places `sites` an edge record of either
/// form was seen at (Graphify 0.9.130, #5969: a repeated call of a resolved
/// pair).
pub(crate) fn fold_record_sites<E: crate::resolver_registry::Rec>(
    edge: &mut E,
    sites: &[Map<String, Value>],
) {
    // The edge's own site again is the same call met by a second pass, not
    // a repeat: before the edge is stamped with its score it would not read
    // as its own provenance, and a later build would drop it.
    let own_site = |evidence: &Map<String, Value>| {
        matches!(
            (evidence.get("source_file"), evidence.get("source_location")),
            (Some(file), Some(line))
                if edge.rec_get("source_file") == Some(file)
                    && edge.rec_get("source_location") == Some(line)
        )
    };
    let repeats: Vec<&dyn crate::record::Properties> = sites
        .iter()
        .filter(|evidence| !own_site(evidence))
        .map(|evidence| evidence as &dyn crate::record::Properties)
        .collect();
    if repeats.is_empty() && !sites.is_empty() {
        return;
    }
    let Value::Object(mut map) = edge.to_value() else {
        return;
    };
    fold_all_seen(&mut map, &repeats);
    match map.remove("also_seen") {
        Some(also) => edge.rec_set("also_seen", also),
        None => {
            edge.rec_shift_remove("also_seen");
        }
    }
}
/// Where a repeated call's site goes, `Ok(i)` the edge `i` a pass was given
/// or `Err(j)` the `j`-th it added, and the site's evidence.
pub(crate) type RepeatSites = Vec<(std::result::Result<usize, usize>, Map<String, Value>)>;
/// Folds every site into its edge, the added edges starting at `base`. Each
/// edge is folded once: a function that calls one method thousands of times
/// has as many sites on one edge.
pub(crate) fn fold_repeat_sites<E: crate::resolver_registry::Rec>(
    edges: &mut [E],
    base: usize,
    sites: RepeatSites,
) {
    let mut by_edge: BTreeMap<usize, Vec<Map<String, Value>>> = BTreeMap::new();
    for (at, evidence) in sites {
        let index = at.unwrap_or_else(|added| base + added);
        by_edge.entry(index).or_default().push(evidence);
    }
    for (index, sites) in by_edge {
        if let Some(edge) = edges.get_mut(index) {
            fold_record_sites(edge, &sites);
        }
    }
}
fn same_relation_is_weaker(
    old: &dyn crate::record::Properties,
    new: &dyn crate::record::Properties,
) -> bool {
    let rank = |attributes: &dyn crate::record::Properties| match attributes
        .get("confidence")
        .and_then(Value::as_str)
    {
        Some("EXTRACTED") => 3,
        Some("INFERRED") => 2,
        Some("AMBIGUOUS") => 1,
        _ => 0,
    };
    let old_rank = rank(old);
    let new_rank = rank(new);
    if old_rank != new_rank {
        return old_rank > new_rank;
    }
    // An AST edge keeps its pair against a semantic copy of the same
    // relation (Graphify 0.9.114, #5334): otherwise a copy with a line won
    // by arrival order and the next update of that document deleted the
    // code fact.
    let ast = |attributes: &dyn crate::record::Properties| {
        attributes.get("_origin").and_then(Value::as_str) == Some("ast")
    };
    if ast(old) != ast(new) {
        return ast(old);
    }
    old.get("source_location").is_some_and(truthy)
        && !new.get("source_location").is_some_and(truthy)
        || old
            .get("confidence_score")
            .and_then(Value::as_f64)
            .zip(new.get("confidence_score").and_then(Value::as_f64))
            .is_some_and(|(old, new)| old > new)
}
pub fn build_from_json(
    extraction: &mut Value,
    directed: bool,
    root: Option<&Path>,
    messages: &mut Diagnostics,
) -> Result<Graph> {
    build_from_json_with(extraction, directed, false, root, messages)
}
/// [`build_from_json`] of an extraction the caller no longer reads: its node
/// and edge records move into the graph instead of being copied, so the
/// graph is built without a second copy of them (the rebuild in `watch`).
/// The graph is the same; the extraction is left without its records.
pub fn build_from_json_consuming(
    extraction: &mut Value,
    directed: bool,
    root: Option<&Path>,
    messages: &mut Diagnostics,
) -> Result<Graph> {
    build_from_json_core(
        extraction, directed, false, root, messages, true, true, true,
    )
}
/// [`build_from_json`] of a saved graph that is only clustered again
/// (`prune_external_stubs=False`, Graphify 0.9.134, #6258): an external
/// import node with no edge left stays, as no import is extracted again and
/// the write guard refuses a graph that lost a node.
pub fn build_from_saved_json(
    extraction: &mut Value,
    directed: bool,
    root: Option<&Path>,
    messages: &mut Diagnostics,
) -> Result<Graph> {
    build_from_json_core(
        extraction, directed, false, root, messages, false, true, false,
    )
}
/// `build_from_json` with the multigraph choice explicit: when `multigraph`
/// is set, edges are keyed by relation so that distinct relations between the
/// same pair survive; same-relation duplicates still fold by confidence.
pub fn build_from_json_with(
    extraction: &mut Value,
    directed: bool,
    multigraph: bool,
    root: Option<&Path>,
    messages: &mut Diagnostics,
) -> Result<Graph> {
    build_from_json_dedup(extraction, directed, multigraph, true, root, messages)
}
/// `build_from_json(..., dedup=False)` (0.9.77): with `dedup` off, distinct
/// non-AST IDs that merely share a file and label are kept apart.
pub fn build_from_json_dedup(
    extraction: &mut Value,
    directed: bool,
    multigraph: bool,
    dedup: bool,
    root: Option<&Path>,
    messages: &mut Diagnostics,
) -> Result<Graph> {
    build_from_json_core(
        extraction, directed, multigraph, root, messages, false, dedup, true,
    )
}
/// Shared body of [`build_from_json_dedup`] and [`build_owned`]. With
/// `consume`, the node and edge records are moved out of `extraction` into
/// the graph instead of cloned; callers that read the extraction afterwards
/// pass `false` and see it exactly as before. `dedup: false` (0.9.77) keeps
/// distinct non-AST IDs that merely share a file and label; AST twins and
/// document-file twins still reconcile.
#[allow(clippy::too_many_arguments)]
fn build_from_json_core(
    extraction: &mut Value,
    directed: bool,
    multigraph: bool,
    root: Option<&Path>,
    messages: &mut Diagnostics,
    consume: bool,
    dedup: bool,
    prune_external_stubs: bool,
) -> Result<Graph> {
    if !extraction.is_object() {
        return Err("Expected extraction object".into());
    }
    let root = resolve_root(root)?;
    if extraction.get("edges").is_none()
        && let Some(links) = extraction.get("links").cloned()
    {
        extraction["edges"] = links;
    }
    // The passes hold the edge list beside the rest of the extraction
    // ([`build_core`]); it goes back afterwards, emptied when consumed.
    let mut edges = match extraction.get_mut("edges") {
        Some(Value::Array(edges)) => std::mem::take(edges),
        _ => Vec::new(),
    };
    let graph = build_core(
        extraction,
        &mut edges,
        directed,
        multigraph,
        root.as_deref(),
        messages,
        consume,
        dedup,
        prune_external_stubs,
    );
    if let Some(Value::Array(slot)) = extraction.get_mut("edges") {
        *slot = edges;
    }
    graph
}
/// A build's root, resolved; `None` for an absent or empty one.
fn resolve_root(root: Option<&Path>) -> Result<Option<PathBuf>> {
    root.filter(|p| !p.as_os_str().is_empty())
        .map(fsutil::resolve_missing)
        .transpose()
        .map_err(crate::Error::from)
}
/// The build passes over an extraction whose edge list is held beside it:
/// JSON values, or the compact records an extract assembled. Every pass reads
/// and edits an edge record exactly as it would the same edge as a JSON
/// object, so both forms build the same graph; records move into the graph
/// with no JSON copy. `extraction` holds the nodes and hyperedges, and an
/// empty `edges` array when its edges are in `edges`.
#[allow(clippy::too_many_arguments)]
fn build_core<R: Record, E: EdgeItem<Record = R>>(
    extraction: &mut Value,
    edges: &mut Vec<E>,
    directed: bool,
    multigraph: bool,
    root: Option<&Path>,
    messages: &mut Diagnostics,
    consume: bool,
    dedup: bool,
    prune_external_stubs: bool,
) -> Result<Graph> {
    if extraction.get("hyperedges").is_none()
        && let Some(hyper) = extraction["graph"]["hyperedges"].as_array()
    {
        extraction["hyperedges"] = json!(hyper);
    }
    let profiled = crate::profile::span("build.core.prepare");
    coerce_non_string_ids(extraction);
    for edge in edges.iter_mut() {
        if let Some(e) = edge.record_mut() {
            coerce_edge_record_ids(e);
        }
    }
    for node in extraction
        .get_mut("nodes")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        let Some(n) = node.as_object_mut() else {
            continue;
        };
        if n.contains_key("source") && !n.contains_key("source_file") {
            let nid = n.get("id").cloned().unwrap_or(json!("?"));
            let affected = edges
                .iter()
                .filter(|e| *item_field(*e, "source") == nid || *item_field(*e, "target") == nid)
                .count();
            messages.stderr.push(format!("[graphicle] WARNING: node '{}' uses field 'source' instead of 'source_file' — {affected} edge(s) may be misrouted. Rename the field to 'source_file' to silence this warning.",python_compat::string(&nid)));
            let source = n.shift_remove("source").unwrap();
            n.insert("source_file".into(), source);
        }
        fold_node_aliases(node);
        node["file_type"] = normalized_file_type(&node["file_type"])?;
    }
    // A hyperedge carries the same confidence pair an edge does, and folds the
    // same legacy or drifted values (Graphify 0.9.92, #4495).
    for he in extraction
        .get_mut("hyperedges")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        messages.stderr.extend(hyperedge_members::normalize(he));
        if let Some(he) = he.as_object_mut() {
            fold_confidence(he);
        }
    }
    for edge in edges.iter_mut() {
        if let Some(e) = edge.record_mut() {
            fold_edge_record_aliases(e);
        }
    }
    // Malformed field types (Graphify 0.9.122, #5539).
    messages
        .stderr
        .extend(crate::build_normalize::repair_extraction_field_types(
            extraction, edges,
        ));
    drop(profiled);
    let profiled = crate::profile::span("build.core.validate");
    // Dangling endpoints are expected here (they become external stubs or
    // are dropped below), so their diagnostics are not built at all.
    let errors = validate::validate_extraction_beside(extraction, edges, false)?;
    drop(profiled);
    let errors: Vec<_> = errors
        .into_iter()
        .filter(|e| !e.contains("does not match any node id"))
        .collect();
    if !errors.is_empty() {
        let mut causes: Vec<(String, Vec<&str>)> = Vec::new();
        let mut indices = HashMap::new();
        for error in &errors {
            let cause = error
                .find("missing required field '")
                .map(|i| {
                    let tail = &error[i..];
                    let end = tail[24..]
                        .find('\'')
                        .map(|j| 24 + j + 1)
                        .unwrap_or(tail.len());
                    tail[..end].to_owned()
                })
                .unwrap_or_else(|| "other schema issue".into());
            let next = causes.len();
            let i = *indices.entry(cause.clone()).or_insert_with(|| {
                causes.push((cause, Vec::new()));
                next
            });
            causes[i].1.push(error);
        }
        let breakdown = causes
            .iter()
            .map(|(cause, errs)| format!("{}x {cause} (e.g. {})", errs.len(), errs[0]))
            .collect::<Vec<_>>()
            .join("; ");
        messages.stderr.push(format!(
            "[graphicle] Extraction warning ({} issues): {breakdown}",
            errors.len()
        ));
    }
    let profiled = crate::profile::span("build.core.remap");
    let rekey = semantic_id_remap(
        extraction["nodes"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]),
        root,
    );
    remap_extraction(extraction, edges, &rekey, false);
    let twins = doc_twin_remap(
        extraction["nodes"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]),
    );
    // The semantic twin keeps the structural metadata of the record it
    // replaces, but its own id, label, location and tier (Graphify 0.9.112).
    if !twins.is_empty()
        && let Some(nodes) = extraction["nodes"].as_array_mut()
    {
        let bare = nodes
            .iter()
            .filter(|n| twins.contains_key(&python_compat::string(&n["id"])))
            .map(|n| (python_compat::string(&n["id"]), n.clone()))
            .collect::<BTreeMap<_, _>>();
        for node in nodes.iter_mut() {
            let id = python_compat::string(&node["id"]);
            let Some(source) = twins
                .iter()
                .find(|(_, doc)| **doc == id)
                .and_then(|(bare_id, _)| bare.get(bare_id))
            else {
                continue;
            };
            let (Some(target), Some(source)) = (node.as_object_mut(), source.as_object()) else {
                continue;
            };
            for (key, value) in source {
                if !["id", "label", "source_location", "_origin"].contains(&key.as_str()) {
                    target.entry(key.clone()).or_insert_with(|| value.clone());
                }
            }
        }
    }
    remap_extraction(extraction, edges, &twins, true);
    drop(profiled);
    let profiled = crate::profile::span("build.core.add_nodes");
    let mut graph = Graph::new(directed, multigraph);
    for node in extraction
        .get_mut("nodes")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        let n = node.as_object_mut().ok_or("Node must be an object")?;
        let Some(nid) = map_field(n, "id").cloned() else {
            continue;
        };
        if scalar_key(&nid).is_none() {
            messages.stderr.push(format!(
                "[graphicle] WARNING: skipping node with non-hashable id {} (must be a string).",
                python_compat::repr(&nid)
            ));
            continue;
        }
        for key in ["source_file", "definition_file"] {
            if let Some(value) = map_field_mut(n, key) {
                *value = norm_source_file(value, root)?;
            }
        }
        let mut attrs = if consume {
            std::mem::take(n)
        } else {
            n.clone()
        };
        attrs.shift_remove("id");
        graph.add_node(nid, attrs)?;
    }
    drop(profiled);
    let profiled = crate::profile::span("build.core.ghosts_aliases");
    // An external stub carried over from an earlier graph is derived data:
    // a cold build of the same tree has no such node and resolves the
    // endpoint through the alias index. Letting the stub match first kept
    // an incremental import on it after the file it names was added, so
    // stubs are only the last resort (Graphify 0.9.127, #5723).
    let stub_ids: FxHashSet<String> = graph
        .nodes
        .iter()
        .filter(|n| external_stub_attributes(&n.attributes))
        .filter_map(|n| n.id.as_str().map(str::to_owned))
        .collect();
    let mut stub_sorted = stub_ids.iter().cloned().collect::<Vec<_>>();
    stub_sorted.sort();
    let stub_norm: FxHashMap<String, String> = stub_sorted
        .into_iter()
        .map(|nid| (ids::normalize_id(&nid), nid))
        .collect();
    let (norm_to_id, alias_to_id) = ghosts_and_aliases(&mut graph, dedup, &stub_ids)?;
    drop(profiled);
    let profiled = crate::profile::span("build.core.edges");
    let edges = if consume {
        std::mem::take(edges)
    } else {
        edges.clone()
    };
    add_edges(
        &mut graph,
        edges,
        (&norm_to_id, &alias_to_id),
        (&stub_ids, &stub_norm),
        directed,
        multigraph,
        root,
        messages,
    )?;
    // A carried-over stub whose edges now resolve elsewhere is referenced
    // by nothing; a cold build never mints it, and the raw write path drops
    // it too (#5723).
    if prune_external_stubs && !stub_ids.is_empty() {
        let mut members = FxHashSet::default();
        for he in extraction
            .get("hyperedges")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|h| h.is_object())
        {
            for key in ["nodes", "members", "node_ids"] {
                if let Some(list) = he.get(key).and_then(Value::as_array) {
                    members.extend(list.iter().filter_map(Value::as_str).map(str::to_owned));
                }
            }
        }
        let mut lonely = stub_ids
            .iter()
            .filter(|s| !members.contains(*s))
            .filter(|s| {
                graph
                    .node_index(&json!(s))
                    .is_some_and(|i| graph.out_edges(i).is_empty() && graph.in_edges(i).is_empty())
            })
            .map(|s| json!(s))
            .collect::<Vec<_>>();
        lonely.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        graph.remove_nodes_from(&lonely)?;
    }
    drop(profiled);
    if let Some(hyperedges) = extraction
        .get_mut("hyperedges")
        .and_then(Value::as_array_mut)
        .filter(|h| !h.is_empty())
    {
        let mut kept = Vec::new();
        for he in hyperedges.iter_mut() {
            if let Some(sf) = he.get_mut("source_file").filter(|v| truthy(v)) {
                *sf = norm_source_file(sf, root)?;
            }
            if let Some(members) = he["nodes"].as_array() {
                let mut valid = Vec::new();
                for raw in members {
                    if scalar_key(raw).is_none() {
                        continue;
                    }
                    let mut member = raw.clone();
                    if graph.node_index(&member).is_none()
                        && let Some(s) = member.as_str()
                        && let Some(id) = norm_to_id.get(&ids::normalize_id(s))
                    {
                        member = json!(id);
                    }
                    if graph.node_index(&member).is_some() {
                        valid.push(member);
                    }
                }
                if valid.is_empty() {
                    messages.stderr.push(format!("[graphicle] WARNING: dropping hyperedge {} — none of its members {} match built nodes.",python_compat::repr(he.get("id").unwrap_or(&json!("?"))),python_compat::repr(&he["nodes"])));
                    continue;
                }
                he["nodes"] = json!(valid);
            }
            kept.push(he.clone());
        }
        if kept.is_empty() {
            messages.stderr.push(format!("[graphicle] WARNING: all {} hyperedge(s) were dropped by member revalidation; graph.json's hyperedge set will be emptied on the next export.",hyperedges.len()));
        }
        graph.attributes["hyperedges"] = json!(kept);
    }
    let profiled = crate::profile::span("build.core.file_labels");
    disambiguate_file_node_labels(&mut graph);
    // Also last, after the method-ghost passes: C# methods display with
    // their owning type (Graphify 0.9.98, #4883).
    qualify_csharp_method_labels(&mut graph);
    drop(profiled);
    Ok(graph)
}
/// Fold semantic ghosts into the AST nodes they shadow (removing them from
/// `graph`), and the table edge endpoints resolve through: normalized ids,
/// ghost ids and file-stem aliases, each to its canonical node id.
/// The normalized-id map (ghost remaps included) and, apart from it, the
/// old-stem alias index (Graphify 0.9.101, #4941).
type EndpointMaps = (FxHashMap<String, String>, FxHashMap<String, String>);
/// `_is_external_stub` over a built node's attributes.
fn external_stub_attributes(attributes: &crate::record::Attributes) -> bool {
    attributes.get("external") == Some(&Value::Bool(true))
        && attributes.get("type").and_then(Value::as_str) == Some("external")
        && !attributes.get("source_file").is_some_and(truthy)
}
fn ghosts_and_aliases(
    graph: &mut Graph,
    dedup: bool,
    stub_ids: &FxHashSet<String>,
) -> Result<EndpointMaps> {
    // Node indices are stable until `remove_nodes_from` below, so the
    // sorted pass can address attributes directly instead of re-hashing ids.
    let mut sorted_nodes = graph
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| {
            n.id.as_str()
                .map(|id| (id.to_owned(), i))
                .ok_or("Graph node IDs must be strings")
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    sorted_nodes.sort_by(|a, b| a.0.cmp(&b.0));
    // `located`, `collisions`, `ast_methods`, `norm_to_id` and `aliases` are
    // only looked up (or visited where each key is handled once), so hash
    // tables give the same result as ordered maps without string comparisons;
    // `ghosts` stays ordered because its visiting order decides overrides.
    let mut located = FxHashMap::<(String, String), String>::default();
    let mut collisions = FxHashSet::default();
    let mut ghosts_by_key = BTreeMap::<(String, String), String>::new();
    let mut ast_files = Vec::new();
    // #3705: (source_file, normalized method name) -> AST `.name()` nodes.
    let mut ast_methods = FxHashMap::<(String, String), Vec<String>>::default();
    let mut method_ghosts = BTreeMap::<String, String>::new();
    for (nid, index) in &sorted_nodes {
        let attributes = &graph.nodes[*index].attributes;
        let label = value_string(attributes, "label")
            .trim_matches(dedup_strings::whitespace)
            .to_owned();
        let sf = value_string(attributes, "source_file");
        if label.is_empty() || sf.is_empty() {
            continue;
        }
        let ast = attributes.get("_origin").is_some_and(|v| v == "ast");
        if attributes.get("source_location").is_some_and(truthy) || ast {
            let key = (sf.clone(), label.clone());
            if ast {
                if located
                    .get(&key)
                    .and_then(|id| graph.node_index(&json!(id)))
                    .is_some_and(|i| {
                        graph.nodes[i]
                            .attributes
                            .get("_origin")
                            .is_some_and(|v| v == "ast")
                    })
                {
                    collisions.insert(key.clone());
                }
                located.insert(key, nid.clone());
                // A persisted C# method label carries its owner (Graphify
                // 0.9.98, #4883): the index keys on the bare `.Name()` form.
                let m_label =
                    crate::extractors::csharp::bare_csharp_method_label(&json!(label), &json!(sf))
                        .unwrap_or_else(|| label.clone());
                if m_label.starts_with('.') && m_label.ends_with("()") {
                    ast_methods
                        .entry((sf.clone(), method_name(&m_label)))
                        .or_default()
                        .push(nid.clone());
                }
                if crate::build_labels::is_file_node_label_str(&label, &sf) {
                    ast_files.push((nid.clone(), sf));
                }
            } else {
                located.entry(key).or_insert_with(|| nid.clone());
            }
        }
    }
    for (nid, index) in &sorted_nodes {
        let attributes = &graph.nodes[*index].attributes;
        if attributes.get("_origin").is_some_and(|v| v == "ast") {
            continue;
        }
        let label = value_string(attributes, "label")
            .trim_matches(dedup_strings::whitespace)
            .to_owned();
        let sf = value_string(attributes, "source_file");
        if label.is_empty() || sf.is_empty() {
            continue;
        }
        let key = (sf, label);
        if collisions.contains(&key) {
            continue;
        }
        if let Some(canonical) = located.get(&key).filter(|n| *n != nid) {
            if !dedup
                && graph.node_index(&json!(canonical)).is_none_or(|i| {
                    graph.nodes[i]
                        .attributes
                        .get("_origin")
                        .is_none_or(|v| v != "ast")
                })
            {
                continue;
            }
            // An independent semantic explanation is no disposable AST twin,
            // even of the same source file (Graphify 0.9.101, #4896).
            if has_independent_semantic_evidence(attributes) {
                continue;
            }
            ghosts_by_key.insert(key, nid.clone());
        } else if !located.contains_key(&key) {
            // #3705: spec-conformant method ghost that omits the class
            // segment / leading dot; remap only on one unambiguous candidate.
            let candidates = ast_methods.get(&(key.0.clone(), method_name(&key.1)));
            if let Some([canonical]) = candidates.map(Vec::as_slice) {
                method_ghosts.insert(nid.clone(), canonical.clone());
            }
        }
    }
    let mut ghosts = method_ghosts;
    for (key, sem) in ghosts_by_key {
        if let Some(ast) = located.get(&key) {
            ghosts.insert(sem, ast.clone());
        }
    }
    for (nid, index) in &sorted_nodes {
        if ghosts.contains_key(nid) {
            continue;
        }
        let attributes = &graph.nodes[*index].attributes;
        if attributes.get("_origin").is_some_and(|v| v == "ast") {
            continue;
        }
        let label = value_string(attributes, "label")
            .trim_matches(dedup_strings::whitespace)
            .to_owned();
        if label.is_empty() {
            continue;
        }
        let matches: BTreeSet<_> = ast_files
            .iter()
            .filter(|(_, sf)| crate::build_labels::is_file_node_label_str(&label, sf))
            .map(|(n, _)| n.clone())
            .collect();
        // Only an evidence-free mention of another file folds by label
        // (Graphify 0.9.101, #4896).
        let own_file = value_string(attributes, "source_file");
        if matches.len() == 1
            && !has_independent_semantic_evidence(attributes)
            && (own_file.is_empty()
                || !crate::build_labels::is_file_node_label_str(&label, &own_file))
        {
            ghosts.insert(nid.clone(), matches.into_iter().next().unwrap());
        }
    }
    graph.remove_nodes_from(&ghosts.keys().map(|s| json!(s)).collect::<Vec<_>>())?;
    // These folds are intentional (#1145, #3344, #3705): the write guards
    // read them as merges, not losses (Graphify 0.9.102, #4955).
    graph
        .dedup_remap
        .extend(ghosts.iter().map(|(k, v)| (k.clone(), v.clone())));
    let mut norm_to_id = FxHashMap::<String, String>::default();
    // Stable order resolves the reference's hash-order ambiguity when two IDs
    // have the same normalized spelling; no insertion is allowed to mint a node.
    for (nid, _) in &sorted_nodes {
        if graph.node_index(&json!(nid)).is_some()
            && !nid.starts_with(ids::STYLESHEET_REFERENCE_PREFIX)
            && !stub_ids.contains(nid)
        {
            norm_to_id.insert(ids::normalize_id(nid), nid.clone());
        }
    }
    for (ghost, canonical) in &ghosts {
        norm_to_id.insert(ids::normalize_id(ghost), canonical.clone());
        norm_to_id.insert(ghost.clone(), canonical.clone());
    }
    // The index lives in [`alias_index`] so the raw (`--no-cluster`) write
    // path resolves endpoints identically (Graphify 0.9.95, #4670).
    let index = alias_index(
        graph
            .nodes
            .iter()
            .filter_map(|node| Some((node.id.as_str()?, &node.attributes))),
    );
    // Kept apart from norm_to_id, not merged into it: the uniqueness check
    // of the alias index only guards two same-stem files of one language,
    // never a same-named node in another language (#4941).
    let alias_to_id: FxHashMap<String, String> = index;
    Ok((norm_to_id, alias_to_id))
}
/// The fields an edge is ordered by: source, target and relation, an
/// endpoint read from its alias (`from`, `to`) when absent.
const ORDER_FIELDS: [(&str, Option<&str>); 3] = [
    ("source", Some("from")),
    ("target", Some("to")),
    ("relation", None),
];
/// An edge's order texts as [`python_compat::string`] gives them, borrowed
/// from the edge (`""` for an absent field, and for an item that is no
/// record); `None` when one is no string, whose text is not stored.
fn order_texts<E: EdgeItem>(edge: &E) -> Option<[&str; 3]> {
    let Some(record) = edge.record() else {
        return Some([""; 3]);
    };
    let mut texts = [""; 3];
    for (text, (key, alias)) in texts.iter_mut().zip(ORDER_FIELDS) {
        match record
            .get(key)
            .or_else(|| alias.and_then(|a| record.get(a)))
        {
            None => {}
            Some(Value::String(s)) => *text = s.as_str(),
            Some(_) => return None,
        }
    }
    Some(texts)
}
/// The indices of `edges` in the order the build adds them: stable by the
/// source, target and relation texts (`sorted(edges, key=...)`). Each key is
/// built once and borrows the edge's own strings; ties keep the list order.
fn edge_order<E: EdgeItem>(edges: &[E]) -> Vec<usize> {
    let mut keyed = Vec::with_capacity(edges.len());
    for (i, edge) in edges.iter().enumerate() {
        let Some(texts) = order_texts(edge) else {
            break;
        };
        keyed.push((texts, i));
    }
    if keyed.len() == edges.len() {
        keyed.sort_unstable();
        return indices(&keyed);
    }
    drop(keyed);
    // Some text is no string: its Python spelling, built for every edge.
    let mut keyed = edges
        .iter()
        .enumerate()
        .map(|(i, edge)| {
            let texts = ORDER_FIELDS.map(|(key, alias)| {
                edge.record()
                    .and_then(|r| r.get(key).or_else(|| alias.and_then(|a| r.get(a))))
                    .map(python_compat::string)
                    .unwrap_or_default()
            });
            (texts, i)
        })
        .collect::<Vec<_>>();
    keyed.sort_unstable();
    indices(&keyed)
}
/// The indices of sorted `(key, index)` pairs, in a list of their own size
/// (collecting the pairs in place would keep the pairs' allocation).
fn indices<K>(keyed: &[(K, usize)]) -> Vec<usize> {
    let mut order = Vec::with_capacity(keyed.len());
    order.extend(keyed.iter().map(|(_, i)| *i));
    order
}
/// Add `edges` in the build's order ([`edge_order`]) under the endpoint,
/// provenance and duplicate rules.
#[allow(clippy::too_many_arguments)]
fn add_edges<R: Record, E: EdgeItem<Record = R>>(
    graph: &mut Graph,
    mut edges: Vec<E>,
    (norm_to_id, alias_to_id): (&FxHashMap<String, String>, &FxHashMap<String, String>),
    (stub_ids, stub_norm): (&FxHashSet<String>, &FxHashMap<String, String>),
    directed: bool,
    multigraph: bool,
    root: Option<&Path>,
    messages: &mut Diagnostics,
) -> Result<()> {
    let order = edge_order(&edges);
    // Each record adds at most one edge slot, so the edge list is allocated
    // once instead of doubling (each doubling copies every slot while the
    // old and the new list are both live).
    graph.reserve_edges(edges.len());
    let mut dropped_schema_edges = 0usize;
    // The list of the edge met last, while it is repeated.
    let mut repeats: Option<Repeats> = None;
    for i in order {
        // Each edge is taken out of the list once: its attributes move into
        // the graph instead of being copied.
        let edge = std::mem::take(&mut edges[i]);
        let mut attrs = edge.into_record().ok_or("Edge must be an object")?;
        for (key, alias) in [("source", "from"), ("target", "to")] {
            if attrs.get(key).is_none()
                && let Some(value) = attrs.get(alias).cloned()
            {
                attrs.put(key, value);
            }
        }
        let (Some(mut src), Some(mut tgt)) =
            (attrs.get("source").cloned(), attrs.get("target").cloned())
        else {
            continue;
        };
        if scalar_key(&src).is_none() || scalar_key(&tgt).is_none() {
            messages.stderr.push(format!("[graphicle] WARNING: skipping edge with non-hashable endpoint (source={}, target={}).",python_compat::repr(&src),python_compat::repr(&tgt)));
            continue;
        }
        let mut u = graph.node_index(&src);
        let mut v = graph.node_index(&tgt);
        let std_include = is_std_angle_include(attrs.get("metadata"));
        let relation_text = attrs
            .get("relation")
            .and_then(Value::as_str)
            .map(str::to_owned);
        for (endpoint, index, is_target) in [(&mut src, &mut u, false), (&mut tgt, &mut v, true)] {
            if index.is_none() || endpoint.as_str().is_some_and(|id| stub_ids.contains(id)) {
                let id = endpoint.as_str().ok_or("Expected string edge endpoint")?;
                // A stylesheet reference resolves to itself (Graphify
                // 0.9.126, 40d48bc1).
                if id.starts_with(ids::STYLESHEET_REFERENCE_PREFIX) {
                    continue;
                }
                let norm = ids::normalize_id(id);
                let call = matches!(relation_text.as_deref(), Some("calls" | "indirect_call"));
                let new = norm_to_id.get(&norm).cloned().or_else(|| {
                    alias_to_id
                        .get(&norm)
                        .filter(|_| !(is_target && std_include))
                        .filter(|target| {
                            !(call
                                && graph.node_index(&json!(target)).is_some_and(|i| {
                                    let a = &graph.nodes[i].attributes;
                                    is_file_node(a.get("label"), a.get("source_file"))
                                }))
                        })
                        .filter(|target| {
                            alias_lang_compatible(
                                attrs.get("source_file"),
                                graph
                                    .node_index(&json!(target))
                                    .and_then(|i| graph.nodes[i].attributes.get("source_file")),
                            )
                        })
                        .cloned()
                });
                // A carried-over external stub is the last resort (#5723).
                let new = new.or_else(|| stub_norm.get(&norm).cloned());
                if let Some(new) = new {
                    *endpoint = json!(new);
                    *index = graph.node_index(endpoint);
                }
            }
        }
        let relation = attrs
            .get("relation")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let relation = relation.as_str();
        if u.is_none() || v.is_none() {
            if EXTERNAL_STUB_RELATIONS.contains(&relation)
                && u.is_some()
                && v.is_none()
                && tgt.is_string()
            {
                mint_external_stub(graph, tgt.as_str().unwrap())?;
                v = graph.node_index(&tgt);
            } else {
                continue;
            }
        }
        let (Some(u), Some(v)) = (u, v) else {
            continue;
        };
        // Relation aliases are folded before validation; a still-missing
        // relation has no trustworthy default, so the edge is dropped rather
        // than persisted (Graphify 0.9.97, #4809).
        if attrs.get("relation").is_none() {
            dropped_schema_edges += 1;
            continue;
        }
        for key in ["source", "target", "target_file", "local_alias"] {
            // The last two are rare: skip hashing the key when absent.
            if attrs.get(key).is_some() {
                attrs.take_key(key);
            }
        }
        for key in ["weight", "confidence_score"] {
            if let Some(value) = attrs.get(key) {
                let value = json!(numeric_field(value));
                attrs.put(key, value);
            }
        }
        if attrs.get("also_seen").is_some() {
            fold_also_seen(&mut attrs, &Map::new());
        }
        if !attrs.get("source_file").is_some_and(truthy) {
            let sf = graph.nodes[u]
                .attributes
                .get("source_file")
                .filter(|v| truthy(v))
                .or_else(|| {
                    graph.nodes[v]
                        .attributes
                        .get("source_file")
                        .filter(|v| truthy(v))
                })
                .cloned()
                .unwrap_or(json!(""));
            attrs.put("source_file", sf);
        }
        if let Some(sf) = attrs.get("source_file") {
            let sf = norm_source_file(sf, root)?;
            attrs.put("source_file", sf);
        }
        // The other places an edge was seen are normalized as its own file
        // is, then folded again, so the same site written two ways is one
        // (Graphify 0.9.130, #5969).
        if let Some(mut also) = attrs.get("also_seen").cloned() {
            if let Some(list) = also.as_array_mut() {
                for evidence in list.iter_mut().filter(|e| e.is_object()) {
                    if let Some(sf) = evidence.get("source_file").filter(|v| truthy(v)) {
                        let sf = norm_source_file(sf, root)?;
                        evidence["source_file"] = sf;
                    }
                }
            }
            attrs.put("also_seen", also);
            fold_also_seen(&mut attrs, &Map::new());
        }
        if let Some(sf) = attrs.get("definition_file").filter(|v| truthy(v)) {
            let sf = norm_source_file(sf, root)?;
            attrs.put("definition_file", sf);
        }
        if ["calls", "imports", "imports_from", "references"].contains(&relation) {
            let ext = |i: usize| {
                let path = graph.nodes[i]
                    .attributes
                    .get("source_file")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                crate::detect_types::suffix(Path::new(path))
            };
            let a = ext(u);
            let b = ext(v);
            let (fa, fb) = (family(&a), family(&b));
            if relation == "calls" {
                // VB shares the "cs" family for imports and references, but a
                // call between VB and C# is a bare-name guess unless the VB
                // resolver bound it to one target, so calls give .vb a family
                // of its own (Graphify 0.9.126, #4573).
                let call_family = |ext: &str, fam: Option<&'static str>| {
                    if ext == ".vb" { Some("vb") } else { fam }
                };
                if attrs.get("confidence").is_some_and(|v| v == "INFERRED")
                    && !a.is_empty()
                    && !b.is_empty()
                    && call_family(&a, fa) != call_family(&b, fb)
                    && !attrs.get("_vbnet_resolved").is_some_and(truthy)
                {
                    continue;
                }
            } else if fa.is_some() && fb.is_some() && fa != fb && fa != Some("liquid") {
                // A `.liquid` file legitimately references assets of other
                // languages (`assets/x.js`); the Liquid extractor only emits
                // file-verified edges (Graphify 0.9.122, 87ee523d).
                continue;
            }
        }
        if src == tgt && EXTERNAL_STUB_RELATIONS.contains(&relation) {
            continue;
        }
        attrs.put("_src", src.clone());
        attrs.put("_tgt", tgt.clone());
        if repeats
            .as_ref()
            .is_some_and(|repeats| !repeats.accepts((u, v), relation, &attrs))
            && let Some(done) = repeats.take()
        {
            done.finish(graph);
        }
        // Before the drops below, so a runtime import that folds into a
        // type-only edge still clears its marker (0.9.80, #3159). The reverse
        // duplicate an undirected graph drops (#1061) is another file's import:
        // the surviving edge keeps its own marker.
        if EXTERNAL_STUB_RELATIONS.contains(&relation) {
            let key = multigraph.then(|| json!(relation));
            if let Some(prior) = graph.edge_attributes_mut(&src, &tgt, key.as_ref()) {
                let reverse_duplicate = !directed
                    && prior.get("relation") == attrs.get("relation")
                    && prior.get("_src") == Some(&tgt)
                    && prior.get("_tgt") == Some(&src);
                if prior
                    .get("relation")
                    .and_then(Value::as_str)
                    .is_some_and(|r| EXTERNAL_STUB_RELATIONS.contains(&r))
                    && !reverse_duplicate
                {
                    fold_type_only(prior, &mut attrs);
                }
            }
        }
        if multigraph {
            let is_generic = |edge: &&crate::graph::Edge| {
                edge.attributes
                    .get("relation")
                    .and_then(Value::as_str)
                    .is_some_and(|r| GENERIC_RELATIONS.contains(&r))
            };
            let key = json!(relation);
            let parallel = graph.edges_between(&src, &tgt);
            // A generic relation adds nothing beside a specific one, whichever
            // arrives first; same-relation duplicates fold as in the parity path.
            if GENERIC_RELATIONS.contains(&relation) && parallel.iter().any(|e| !is_generic(e)) {
                continue;
            }
            if let Some(existing) = parallel.iter().find(|e| e.key == key) {
                let old = &existing.attributes;
                if !directed && old.get("_src") == Some(&tgt) && old.get("_tgt") == Some(&src) {
                    continue;
                }
                if same_relation_is_weaker(old, &attrs) {
                    continue;
                }
            }
            let superseded: Vec<Value> = if GENERIC_RELATIONS.contains(&relation) {
                Vec::new()
            } else {
                parallel
                    .iter()
                    .filter(|e| is_generic(e))
                    .map(|e| e.key.to_value())
                    .collect()
            };
            for generic in &superseded {
                graph.remove_edge(&src, &tgt, Some(generic))?;
            }
            graph.add_edge(src, tgt, Some(key), attrs)?;
            continue;
        }
        let mut stamp_reverse_import = false;
        let mut stamp_reverse_call = None;
        if let Some(existing) = graph.edges_between(&src, &tgt).first() {
            let old = &existing.attributes;
            let reverse = old.get("_src") == Some(&tgt) && old.get("_tgt") == Some(&src);
            if !directed && reverse && old.get("relation") == attrs.get("relation") {
                // For an import the dropped leg is the other half of a
                // two-file cycle: the kept edge is stamped so
                // find_import_cycles still sees it; a type-only or deferred
                // import closes no cycle (Graphify 0.9.98, #4839).
                stamp_reverse_import = matches!(relation, "imports_from" | "re_exports")
                    && !attrs.get("type_only").is_some_and(truthy)
                    && !attrs.get("deferred").is_some_and(truthy);
                if !stamp_reverse_import {
                    // A dropped mutual-call leg is the other direction of a
                    // real call pair: the kept edge carries the dropped leg's
                    // call sites, so callers, callees, chain and path still
                    // see that direction (Graphify 0.9.130, #5966).
                    if matches!(relation, "calls" | "indirect_call") {
                        stamp_reverse_call = Some(json!({
                            "source_file": attrs.get("source_file").cloned().unwrap_or(Value::Null),
                            "source_location": attrs.get("source_location").cloned().unwrap_or(Value::Null),
                        }));
                    } else {
                        continue;
                    }
                }
            }
        }
        if stamp_reverse_import {
            if let Some(old) = graph.edge_attributes_mut(&src, &tgt, None) {
                old.put("reverse_import", json!(true));
            }
            continue;
        }
        if let Some(site) = stamp_reverse_call {
            if let Some(old) = graph.edge_attributes_mut(&src, &tgt, None) {
                match old.get("reverse_call").cloned() {
                    Some(mut stamp) if stamp.is_object() => {
                        // Several dropped call sites accumulate under
                        // `also_seen` instead of keeping only the last one.
                        let pair =
                            |v: &Value| (v["source_file"].clone(), v["source_location"].clone());
                        let key = pair(&site);
                        let known = std::iter::once(pair(&stamp))
                            .chain(
                                stamp["also_seen"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .filter(|v| v.is_object())
                                    .map(pair),
                            )
                            .any(|k| k == key);
                        if !known {
                            if !stamp["also_seen"].is_array() {
                                stamp["also_seen"] = json!([]);
                            }
                            stamp["also_seen"].as_array_mut().unwrap().push(site);
                            old.put("reverse_call", stamp);
                        }
                    }
                    _ => {
                        old.put("reverse_call", site);
                    }
                }
            }
            continue;
        }
        let mut same_relation = None;
        let mut replacing = false;
        if let Some(existing) = graph.edges_between(&src, &tgt).first() {
            replacing = true;
            let old = &existing.attributes;
            let reverse = old.get("_src") == Some(&tgt) && old.get("_tgt") == Some(&src);
            // Different relations in opposite directions only share a pair
            // because the graph is undirected: a type's `method`/`contains`
            // edge beats its member's usage edge back, a call or a static
            // property or constant read (0.9.83, #4256; Graphify 0.9.114,
            // #2391). Any other relation keeps last-write. If the usage edge
            // is stored first, the membership edge replaces it below.
            if !directed
                && reverse
                && old
                    .get("relation")
                    .and_then(Value::as_str)
                    .is_some_and(|r| STRUCTURAL_MEMBER_RELATIONS.contains(&r))
                && MEMBER_USAGE_RELATIONS.contains(&relation)
            {
                continue;
            }
            if GENERIC_RELATIONS.contains(&relation)
                && old.get("relation").is_some_and(|v| !v.is_null())
                && !old
                    .get("relation")
                    .and_then(Value::as_str)
                    .is_some_and(|s| GENERIC_RELATIONS.contains(&s))
            {
                continue;
            }
            // A file that both imports a symbol and calls it from module-level
            // code keeps the call: the call implies the import, not the other
            // way round (Graphify 0.9.134, #6297).
            if relation == "imports" && old.get("relation").and_then(Value::as_str) == Some("calls")
            {
                continue;
            }
            if old.get("relation") == attrs.get("relation") {
                same_relation = Some(same_relation_is_weaker(old, &attrs));
                if repeats.is_none() {
                    repeats = Repeats::of((u, v), relation, old, &attrs);
                }
                if same_relation == Some(false) {
                    // The incoming edge wins: it keeps the stored edge's
                    // provenance in `also_seen` (#4881).
                    match &mut repeats {
                        Some(repeats) => repeats.fold(&attrs, old),
                        None => fold_also_seen(&mut attrs, old),
                    }
                }
            }
        }
        if same_relation == Some(true) {
            // The stored edge wins and records the incoming one's
            // provenance (#4881).
            if let Some(old) = graph.edge_attributes_mut(&src, &tgt, None) {
                match &mut repeats {
                    Some(repeats) => repeats.fold(&*old, &attrs),
                    None => fold_also_seen(old, &attrs),
                }
            }
            continue;
        }
        if replacing {
            // The stored attributes are merged with the incoming ones: a
            // field only the loser carried (its score, its line, its
            // also_seen) would otherwise stay on the winner. That holds when
            // a different relation replaces the stored edge too (Graphify
            // 0.9.121, edbb8142).
            let stale: Vec<&str> = EVIDENCE_KEYS
                .iter()
                .copied()
                .chain(repeats.is_none().then_some("also_seen"))
                .filter(|k| attrs.get(k).is_none())
                .collect();
            if let Some(old) = graph.edge_attributes_mut(&src, &tgt, None) {
                for key in stale {
                    old.take_key(key);
                }
            }
        }
        graph.add_edge(src, tgt, None, attrs)?;
    }
    if let Some(repeats) = repeats {
        repeats.finish(graph);
    }
    if dropped_schema_edges > 0 {
        messages
            .stderr
            .push(schema_invalid_edges_warning(dropped_schema_edges));
    }
    Ok(())
}
pub fn build(
    extractions: &[Value],
    options: &BuildOptions,
    messages: &mut Diagnostics,
    client: Option<&mut dyn TiebreakClient>,
) -> Result<Graph> {
    build_owned(extractions.to_vec(), options, messages, client)
}
/// The lists of the extractions a build combines, in order, apart from the
/// edges ([`combine`]).
struct Combined {
    nodes: Vec<Value>,
    hyperedges: Vec<Value>,
    /// Receiver-resolution leftovers (`ExtractOptions::receiver_resolution`)
    /// ride along as a graph attribute so reports can list them; the parity
    /// extraction never carries the key.
    unresolved_calls: Vec<Value>,
}
/// The extractions' lists combined in order, and their edges beside them.
fn combine(extractions: Vec<Value>) -> Result<(Combined, Vec<Value>)> {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut hyperedges = Vec::new();
    let mut unresolved_calls: Vec<Value> = Vec::new();
    for extraction in extractions {
        let Value::Object(mut extraction) = extraction else {
            continue;
        };
        for (key, target) in [
            ("nodes", &mut nodes),
            ("edges", &mut edges),
            ("hyperedges", &mut hyperedges),
        ] {
            if let Some(values) = extraction.shift_remove(key) {
                let Value::Array(values) = values else {
                    return Err(format!("Expected {key} array").into());
                };
                if target.is_empty() {
                    *target = values;
                } else {
                    target.extend(values);
                }
            }
        }
        if let Some(Value::Array(values)) = extraction.shift_remove("unresolved_calls") {
            unresolved_calls.extend(values);
        }
    }
    Ok((
        Combined {
            nodes,
            hyperedges,
            unresolved_calls,
        },
        edges,
    ))
}
/// [`build`] over extractions the caller no longer needs: node and edge
/// records are moved into the graph rather than copied, which halves the peak
/// footprint of a large build. Output is identical to [`build`].
pub fn build_owned(
    extractions: Vec<Value>,
    options: &BuildOptions,
    messages: &mut Diagnostics,
    client: Option<&mut dyn TiebreakClient>,
) -> Result<Graph> {
    let (combined, edges) = combine(extractions)?;
    build_combined(combined, edges, options, messages, client)
}
/// [`build_owned`] of one extraction whose edges start with `records`, the
/// compact edge records an extract assembled, held beside it: the graph is
/// the one [`build_owned`] builds with those records as JSON objects in front
/// of the extraction's own edges, but they move into it with no JSON copy,
/// and the extraction's own edges convert to records too.
pub(crate) fn build_owned_records(
    extraction: Value,
    records: Vec<Attributes>,
    options: &BuildOptions,
    messages: &mut Diagnostics,
    client: Option<&mut dyn TiebreakClient>,
) -> Result<Graph> {
    let (combined, json_edges) = combine(vec![extraction])?;
    if !json_edges.iter().all(Value::is_object) {
        // Only the JSON form holds an edge that is not an object.
        let mut edges = Vec::with_capacity(records.len() + json_edges.len());
        edges.extend(records.into_iter().map(Value::from));
        edges.extend(json_edges);
        return build_combined(combined, edges, options, messages, client);
    }
    let mut edges = records;
    edges.reserve_exact(json_edges.len());
    edges.extend(
        json_edges
            .into_iter()
            .filter_map(EdgeItem::into_record)
            .map(Attributes::from),
    );
    build_combined(combined, edges, options, messages, client)
}
/// The body of [`build_owned`] over combined lists, with the edges in either
/// form ([`build_core`]).
fn build_combined<R: Record, E: EdgeItem<Record = R>>(
    combined: Combined,
    mut edges: Vec<E>,
    options: &BuildOptions,
    messages: &mut Diagnostics,
    client: Option<&mut dyn TiebreakClient>,
) -> Result<Graph> {
    let Combined {
        nodes,
        hyperedges,
        unresolved_calls,
    } = combined;
    let mut combined = Map::new();
    combined.insert("nodes".into(), Value::Array(nodes));
    // The edges are held beside the rest (`build_core`).
    combined.insert("edges".into(), Value::Array(Vec::new()));
    combined.insert("hyperedges".into(), Value::Array(hyperedges));
    let mut combined = Value::Object(combined);
    let root = resolve_root(options.root.as_deref())?;
    let mut dedup_collapsed = 0;
    let mut dedup_remap = std::collections::BTreeMap::new();
    if options.dedup && !combined["nodes"].as_array().unwrap().is_empty() {
        let profiled = crate::profile::span("build.dedup_prepare");
        coerce_non_string_ids(&mut combined);
        for edge in edges.iter_mut() {
            if let Some(e) = edge.record_mut() {
                coerce_edge_record_ids(e);
            }
        }
        // Before dedup, which keys on id and label (Graphify 0.9.122).
        messages
            .stderr
            .extend(crate::build_normalize::repair_extraction_field_types(
                &mut combined,
                &mut edges,
            ));
        for node in combined["nodes"].as_array_mut().unwrap() {
            fold_node_aliases(node);
            if node.is_object() {
                for key in ["source_file", "definition_file"] {
                    if let Some(sf) = node.get_mut(key) {
                        *sf = norm_source_file(sf, root.as_deref())?;
                    }
                }
            }
        }
        let take = |combined: &mut Value, key: &str| match combined[key].take() {
            Value::Array(values) => values,
            _ => vec![],
        };
        let mut hyperedges = take(&mut combined, "hyperedges");
        let nodes = take(&mut combined, "nodes");
        let before_dedup = nodes.len();
        drop(profiled);
        let profiled = crate::profile::span("build.dedup");
        let (result, deduped) = dedup::deduplicate_records(
            nodes,
            std::mem::take(&mut edges),
            &DedupOptions {
                communities: Map::new(),
                dedup_llm_backend: options.dedup_llm_backend.clone(),
                root: root.clone(),
                protected_ids: options.protected_ids.iter().cloned().collect(),
            },
            Some(&mut hyperedges),
            client,
        )?;
        edges = deduped;
        dedup_collapsed = before_dedup.saturating_sub(result.nodes.len());
        dedup_remap = result.remap;
        combined["nodes"] = Value::Array(result.nodes);
        combined["hyperedges"] = Value::Array(hyperedges);
        messages.stdout.extend(result.stdout);
        messages.stderr.extend(result.stderr);
        drop(profiled);
    }
    let _profiled = crate::profile::span("build.core");
    // The core resolves the root again, as `build_from_json` does.
    let root = resolve_root(root.as_deref())?;
    let mut graph = build_core(
        &mut combined,
        &mut edges,
        options.directed,
        options.multigraph,
        root.as_deref(),
        messages,
        true,
        options.dedup,
        true,
    )?;
    // Which ids dedup folded into which survivor, for the write guard
    // (Graphify 0.9.101, #4940).
    graph.dedup_remap.extend(dedup_remap);
    // The extract CLI reads this to tell a dedup shrink from a file deletion
    // (#3774); `to_json` never stores it in graph.json.
    if dedup_collapsed > 0 {
        graph.attributes[DEDUP_COLLAPSED] = json!(dedup_collapsed);
    }
    if !unresolved_calls.is_empty() {
        graph.attributes["unresolved_calls"] = json!(unresolved_calls);
    }
    Ok(graph)
}
/// Graph attribute: nodes this build's dedup merged away (Graphify #3774).
pub const DEDUP_COLLAPSED: &str = "_dedup_collapsed";
/// Graph attribute: saved nodes a `build_merge` prune removed (Graphify #3774).
pub const PRUNED_NODE_COUNT: &str = "_pruned_node_count";
/// Read and remove the #3774 shrink counters `(dedup collapsed, pruned)` that
/// [`build`] and [`build_merge`] stash on the graph for the extract CLI.
pub fn take_shrink_accounting(graph: &mut Graph) -> (u64, u64) {
    let Some(attributes) = graph.attributes.as_object_mut() else {
        return (0, 0);
    };
    let mut take = |key: &str| {
        attributes
            .shift_remove(key)
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
    };
    (take(DEDUP_COLLAPSED), take(PRUNED_NODE_COUNT))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::{self, ExtractOptions};

    /// A build's graph (node-link form) and messages, or its error.
    fn outcome(result: Result<Graph>, messages: &Diagnostics) -> String {
        let graph = match result {
            Ok(graph) => serde_json::to_string(&graph.to_node_link("links")).unwrap(),
            Err(e) => format!("error: {e}"),
        };
        format!("{graph}\n{:?}\n{:?}", messages.stdout, messages.stderr)
    }

    /// An edge's repeats folded together ([`Repeats`]) give the graph that
    /// folding them one by one gives, byte for byte: repeats of every shape,
    /// in every order of rank, file and line, with and without lists of
    /// their own, in both kinds of graph.
    #[test]
    fn repeats_folded_together_are_those_folded_one_by_one() {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut pick = |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        for round in 0..200 {
            let nodes: Vec<Value> = ["a", "b", "c"]
                .iter()
                .map(|id| {
                    json!({"id": id, "label": id, "file_type": "code", "source_file": format!("{id}.py")})
                })
                .collect();
            // Most rounds repeat one kind of edge; the others mix them.
            let mixed = round % 3 == 0;
            let mut edges = Vec::new();
            for _ in 0..60 {
                let mut edge = json!({
                    "source": if pick(8) == 0 { "b" } else { "a" },
                    "target": if pick(8) == 0 { "c" } else { "b" },
                    "relation": if mixed && pick(6) == 0 { "references" } else { "calls" },
                    "confidence": match pick(if mixed { 8 } else { 1 }) {
                        1 => "INFERRED",
                        2 => "AMBIGUOUS",
                        3 => "GUESSED",
                        _ => "EXTRACTED",
                    },
                    "source_file": if pick(4) == 0 { "b.py" } else { "a.py" },
                    "source_location": format!("L{}", pick(40)),
                });
                if mixed {
                    match pick(9) {
                        0 => edge["confidence_score"] = json!(0.4),
                        1 => edge["confidence_score"] = json!(-0.0),
                        2 => edge["source_location"] = json!(pick(9)),
                        3 => edge["source_location"] = Value::Null,
                        4 => edge["weight"] = json!(2),
                        5 => {
                            edge["also_seen"] = json!([
                                {"source_file": "a.py", "source_location": format!("L{}", pick(40)),
                                 "confidence": "EXTRACTED"},
                                {"source_file": "c.py", "source_location": "L1"}
                            ]);
                        }
                        _ => (),
                    }
                } else if round % 3 == 1 {
                    edge["confidence_score"] = json!(1.0 / (1 + pick(3)) as f64);
                }
                edges.push(edge);
            }
            for directed in [false, true] {
                let built = |from: usize| {
                    REPEATS_FROM.with(|cell| cell.set(from));
                    let mut extraction = json!({"nodes": nodes, "edges": edges, "hyperedges": []});
                    let mut messages = Diagnostics::default();
                    let graph = build_from_json(&mut extraction, directed, None, &mut messages);
                    REPEATS_FROM.with(|cell| cell.set(32));
                    outcome(graph, &messages)
                };
                let one_by_one = built(usize::MAX);
                for from in [1, 2, 7] {
                    assert_eq!(
                        built(from),
                        one_by_one,
                        "round {round}, directed {directed}, from {from}"
                    );
                }
            }
        }
    }

    /// Semantic-tier nodes, edges and a hyperedge beside the AST ones, which
    /// reach every build pass that reads or edits an edge: endpoint and
    /// relation aliases, numeric ids and confidence, a document twin, a dedup
    /// merge, an extension collision and a path collision (with a reference
    /// that cannot be attributed), a schema warning, a field named `source`
    /// and an external stub. `code` is an AST node id they point at.
    fn semantic(code: &str) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
        let doc = |id: &str, label: &str, file: &str| json!({"id": id, "label": label, "file_type": "document", "source_file": file});
        let refs = |source: &str, target: &str, file: &str| {
            json!({"source": source, "target": target, "relation": "references",
                   "confidence": "EXTRACTED", "source_file": file})
        };
        let nodes = vec![
            doc("guide", "Guide", "docs/guide.md"),
            doc("guide_doc", "Guide doc", "docs/guide.md"),
            json!({"id": "payment_gateway", "label": "Payment Gateway Service",
                   "file_type": "concept", "source_file": "docs/notes.md"}),
            json!({"id": "payment_gateway_2", "label": "payment gateway service",
                   "file_type": "concept", "source_file": "docs/notes.md", "description": "dup"}),
            doc("x_overview", "Overview", "a/x.md"),
            doc("x_overview", "Overview", "b/x.md"),
            doc("site_page_intro", "Intro", "site/page.md"),
            doc("site_page_intro", "Intro", "site/page.html"),
            json!({"id": 42, "label": "Answer", "file_type": "concept", "source_file": "docs/notes.md"}),
            json!({"id": "legacy", "label": "Legacy", "file_type": "concept", "source": "docs/legacy.md"}),
        ];
        let edges = vec![
            refs("guide_doc", "guide", "docs/guide.md"),
            json!({"source": "payment_gateway", "target": "payment_gateway_2",
                   "relation": "semantically_similar_to", "confidence": "INFERRED",
                   "confidence_score": 0.9, "source_file": "docs/notes.md"}),
            json!({"from": "payment_gateway_2", "to": code, "type": "mentions",
                   "confidence": 0.6, "source_file": "docs/notes.md", "weight": "2"}),
            refs("x_overview", "guide", "a/x.md"),
            refs("x_overview", "guide", "b/x.md"),
            refs("guide", "x_overview", "docs/guide.md"),
            refs("site_page_intro", "guide", "site/page.html"),
            json!({"source": 42, "target": "guide", "relation": "references",
                   "confidence": "EXTRACTED", "source_file": "docs/notes.md"}),
            json!({"source": "legacy", "target": "guide", "relation": "references",
                   "source_file": "docs/legacy.md"}),
            json!({"source": "guide", "target": "external_mod", "relation": "imports",
                   "confidence": "EXTRACTED", "source_file": "docs/guide.md"}),
            json!({"source": code, "target": "guide", "relation": "references",
                   "confidence": "INFERRED", "source_file": ""}),
        ];
        let hyperedges = vec![
            json!({"id": "flow", "label": "Flow", "relation": "participate_in",
            "confidence": "INFERRED", "source_file": "docs/guide.md",
            "nodes": ["guide", "x_overview", "payment_gateway_2", 42]}),
        ];
        (nodes, edges, hyperedges)
    }

    fn with(extraction: &Value, key: &str, items: &[Value]) -> Value {
        let mut out = extraction.clone();
        let mut all = out[key].as_array().cloned().unwrap_or_default();
        all.extend_from_slice(items);
        out[key] = Value::Array(all);
        out
    }

    /// The JSON build of `json` against the record build of `beside` with
    /// `records` in front of its edges, under several build options.
    fn assert_same_builds(json: &Value, beside: &Value, records: &[Attributes], root: &Path) {
        for (dedup, directed, multigraph) in [
            (true, false, false),
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            let options = BuildOptions {
                dedup,
                directed,
                multigraph,
                root: Some(root.to_path_buf()),
                ..Default::default()
            };
            let mut old = Diagnostics::default();
            let want = build_owned(vec![json.clone()], &options, &mut old, None);
            let mut new = Diagnostics::default();
            let got =
                build_owned_records(beside.clone(), records.to_vec(), &options, &mut new, None);
            assert_eq!(
                outcome(got, &new),
                outcome(want, &old),
                "dedup {dedup}, directed {directed}, multigraph {multigraph}"
            );
        }
    }

    /// The extract command builds the edge records assembly leaves (and the
    /// JSON edges after them) into exactly the graph, messages and errors
    /// that the JSON build of the same edges gives.
    #[test]
    fn assembled_records_build_exactly_like_json_edges() {
        let _serial = crate::extractors::parse_cache::test_serial();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let write = |rel: &str, text: &str| {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        };
        write("go.mod", "module example.com/demo\n\ngo 1.22\n");
        let mut native = vec![
            write(
                "a/a.go",
                "package a\n\nfunc Alpha() int { return 1 }\n\ntype Thing struct{}\n\nfunc (t *Thing) Do() int { return Alpha() }\n",
            ),
            write(
                "a/a2.go",
                "package a\n\nfunc Beta() int { return Alpha() }\n",
            ),
            write(
                "b/b.go",
                "package b\n\nimport (\n\t\"fmt\"\n\t\"example.com/demo/a\"\n)\n\nfunc Bravo() { fmt.Println(a.Alpha()); Charlie() }\n\nfunc Charlie() {}\n",
            ),
            write(
                "py/models.py",
                "class Base:\n    def run(self):\n        return 1\n\n\nclass Child(Base):\n    def go(self):\n        return self.run()\n",
            ),
            write(
                "py/app.py",
                "import models\nfrom models import Child\n\n\ndef main():\n    c = Child()\n    models.Base().run()\n    return c.go()\n",
            ),
            write("sh/run.sh", "#!/bin/bash\nsource ./lib.sh\nhelper\n"),
            write("sh/lib.sh", "helper() {\n  echo hi\n}\n"),
            write(
                "c/main.c",
                "int util(void);\nint main(void) { return util(); }\n",
            ),
            write("c/util.c", "int util(void) { return 1; }\n"),
        ];
        native.sort();
        let mut all = native.clone();
        all.extend([
            write(
                "ts/a.ts",
                "export class Greeter {\n  greet(): string { return this.name(); }\n  name(): string { return 'x'; }\n}\n",
            ),
            write(
                "ts/b.ts",
                "import { Greeter } from './a';\n\nexport function run(): string {\n  const g = new Greeter();\n  return g.greet();\n}\n",
            ),
            write(
                "src/lib.rs",
                "pub struct S;\n\nimpl S {\n    pub fn f(&self) -> usize { self.g() }\n    fn g(&self) -> usize { 1 }\n}\n",
            ),
            write(
                "java/A.java",
                "package demo;\n\npublic class A {\n  public int f() { return g(); }\n  int g() { return 1; }\n}\n",
            ),
            write(
                "java/B.java",
                "package demo;\n\nimport demo.A;\n\npublic class B {\n  public int h() { return new A().f(); }\n}\n",
            ),
            write("rb/a.rb", "class Foo\n  def bar\n    baz\n  end\n\n  def baz\n    1\n  end\nend\n"),
            write(
                "php/a.php",
                "<?php\nclass P {\n  public function f() { return $this->g(); }\n  public function g() { return 1; }\n}\n",
            ),
            write(
                "kt/A.kt",
                "package demo\n\nclass K {\n  fun f(): Int = g()\n  fun g(): Int = 1\n}\n",
            ),
            write(
                "cs/A.cs",
                "namespace Demo {\n  public class C {\n    public int F() { return G(); }\n    int G() { return 1; }\n  }\n}\n",
            ),
            write(
                "swift/A.swift",
                "class W {\n  func f() -> Int { return g() }\n  func g() -> Int { return 1 }\n}\n",
            ),
            write(
                "cpp/a.cpp",
                "#include \"a.hpp\"\n\nint Q::f() { return g(); }\nint Q::g() { return 1; }\n",
            ),
            write("cpp/a.hpp", "class Q {\npublic:\n  int f();\n  int g();\n};\n"),
        ]);
        all.sort();
        let options = ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("cache")),
            use_cache: false,
            parallel: false,
            ..Default::default()
        };
        let code_node = |extraction: &Value| {
            extraction["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|n| {
                    n["source_file"]
                        .as_str()
                        .is_some_and(|f| f.ends_with(".go"))
                })
                .and_then(|n| n["id"].as_str())
                .unwrap()
                .to_owned()
        };

        // Go, Python, Bash and C keep the record form through assembly; the
        // other languages' JSON resolvers leave JSON edges, which convert.
        for paths in [&native, &all] {
            let json = extract::extract(paths, &options).unwrap();
            assert_eq!(
                serde_json::to_string(
                    &extract::extract_assembled(paths, &options)
                        .unwrap()
                        .into_value()
                )
                .unwrap(),
                serde_json::to_string(&json).unwrap()
            );
            let (beside, records) = extract::extract_assembled(paths, &options)
                .unwrap()
                .into_parts();
            assert!(!records.is_empty());
            assert_eq!(beside["edges"], json!([]));
            let (nodes, edges, hyperedges) = semantic(&code_node(&json));
            let plain = |e: &Value| with(&with(e, "nodes", &nodes), "hyperedges", &hyperedges);
            assert_same_builds(&json, &beside, &records, &root);
            assert_same_builds(
                &with(&plain(&json), "edges", &edges),
                &with(&plain(&beside), "edges", &edges),
                &records,
                &root,
            );
            // A JSON edge that is no object fails both builds the same way.
            let broken = [edges.clone(), vec![json!("not an edge")]].concat();
            assert_same_builds(
                &with(&plain(&json), "edges", &broken),
                &with(&plain(&beside), "edges", &broken),
                &records,
                &root,
            );
        }
    }
}
#[cfg(test)]
mod edge_family_tests {
    /// Graphify 0.9.112 (#5247): every extension extraction gives a family
    /// has one in the cross-language edge guard.
    #[test]
    fn edge_guard_covers_the_extract_languages() {
        for ext in [
            ".dart", ".vue", ".svelte", ".kts", ".vb", ".sql", ".sh", ".ps1", ".zig", ".ex", ".jl",
            ".phtml", ".cbl", ".erl", ".sol", ".r",
        ] {
            assert!(super::family(ext).is_some(), "{ext}");
        }
        assert_eq!(super::family(".vue"), super::family(".ts"));
        assert_eq!(super::family(".vb"), super::family(".cs"));
    }
}
