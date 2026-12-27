// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/__main__.py, graphify/serve.py
//! Native graph query service and MCP stdio boundary.
use crate::{
    Result,
    graph::Graph,
    paths, security, serve_find,
    serve_search::*,
    serve_text::*,
    stored_paths::{self, Home},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    io::{BufRead, Write},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::Instant,
};
pub fn load_graph(path: &Path) -> Result<Graph> {
    let path = checked_graph_path(path)?;
    let mut graph = read_graph_file(&path)?;
    graph.attributes["_learning_overlay"] =
        crate::reflect::load_learning_overlay(&path).unwrap_or(json!({}));
    Ok(graph)
}
/// The resolved graph path after the checks `load_graph` applies first.
fn checked_graph_path(path: &Path) -> Result<PathBuf> {
    let path = crate::extractors::resolution::resolved(path);
    stored_paths::check_graph_file(&path)?;
    if path.extension().and_then(|s| s.to_str()) != Some("json") {
        return Err(format!("Graph path must be a .json file, got: {}", path.display()).into());
    }
    if !crate::fsutil::may_follow(&path) {
        return Err(format!("Refusing unsafe graph path: {}", path.display()).into());
    }
    if !path.exists() {
        return Err(format!("Graph file not found: {}", path.display()).into());
    }
    security::check_own_graph_size_cap(&path)?;
    Ok(path)
}
/// `load_graph` without the learning overlay: everything read from graph.json.
fn read_graph_file(path: &Path) -> Result<Graph> {
    let b = crate::fsutil::read_local_bounded(path, security::max_graph_file_bytes())
        .map_err(crate::Error::from)?;
    let mut data = serde_json::from_slice::<Value>(&b).map_err(|e| {
        format!(
            "graph.json is corrupted ({e}). Re-run {} to rebuild.",
            crate::cli::program()
        )
    })?;
    if !data.is_object() {
        return Err("Graph JSON must be an object".into());
    }
    let home = Home::of(path.parent().unwrap_or(Path::new("")));
    stored_paths::drop_remote_sources(&mut data, &home);
    if data.get("links").is_none() {
        data["links"] = data.get_mut("edges").map(Value::take).unwrap_or(json!([]));
    }
    if let Some(links) = data.get_mut("links").and_then(Value::as_array_mut) {
        crate::extractors::evidence::filter_links(links);
    }
    let directed = data["directed"].as_bool().unwrap_or(false);
    data["directed"] = json!(true);
    // Repair a file whose links hold parallel edges while its flag says
    // otherwise (older writers restored original links verbatim), forced like
    // `directed` above so the load keeps every relationship (Graphify 0.9.92,
    // #4500).
    crate::build::mark_parallel_links(&mut data);
    // The node-link loader keeps only `graph` of the top-level keys, so the
    // build commit the graph.json writer stores is kept by hand (#3354).
    let commit = data
        .get("built_at_commit")
        .and_then(Value::as_str)
        .map(|s| s.trim_matches(crate::dedup_strings::whitespace))
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut graph = Graph::from_node_link_owned(data, "links")?;
    graph.attributes["_logical_directed"] = json!(directed);
    if let Some(commit) = commit {
        graph.attributes["_built_at_commit"] = json!(commit);
    }
    Ok(graph)
}
/// `_neighbor_lines` (Graphify 0.9.92, #4500): one line per relationship
/// incident to node `i`, outgoing first. Parallel edges between the same pair
/// each render as their own line with their own metadata. `relation_filter`
/// keeps the edges whose lowercased relation contains it.
pub fn neighbor_lines(g: &Graph, i: usize, relation_filter: &str) -> Vec<String> {
    let mut lines = vec![];
    for incoming in [false, true] {
        for nb in neighbors(g, i, incoming) {
            let (a, b) = if incoming { (nb, i) } else { (i, nb) };
            for e in g.edges_between(&g.nodes[a].id, &g.nodes[b].id) {
                let get = |k| e.attributes.get(k).map(string).unwrap_or_default();
                let relation = get("relation");
                if !relation_filter.is_empty() && !relation.to_lowercase().contains(relation_filter)
                {
                    continue;
                }
                // The relation site (the call or import line), not a def line.
                let loc = e
                    .attributes
                    .get("source_location")
                    .filter(|v| crate::build::truthy(v))
                    .map(string)
                    .unwrap_or_default();
                let at = if loc.is_empty() {
                    String::new()
                } else {
                    format!(
                        " at={}:{}",
                        sanitize(&text(
                            e.attributes.get("source_file").unwrap_or(&Value::Null)
                        )),
                        sanitize(&loc)
                    )
                };
                lines.push(format!(
                    "  {} {} [{}] [{}]{at}",
                    if incoming { "<--" } else { "-->" },
                    label_text(g, nb),
                    sanitize(&relation),
                    sanitize(&crate::serve_search::confidence_tag(&e.attributes))
                ));
            }
        }
    }
    lines
}
/// `GraphContext::new(load_graph(path)?)`, with the graph and its index read
/// from the query snapshot when it is current (`crate::snapshot`). The
/// learning overlay depends on more than graph.json and is always recomputed.
pub fn load_context(path: &Path) -> Result<GraphContext> {
    let path = checked_graph_path(path)?;
    let build = || {
        let graph = read_graph_file(&path)?;
        let index = SearchIndex::new(&graph);
        Ok((graph, index))
    };
    // A `--min-evidence` load has its own snapshot (the filtered graph).
    let (mut graph, index) = crate::snapshot::load(&path, crate::snapshot::Variant::Serve, build)?;
    graph.attributes["_learning_overlay"] =
        crate::reflect::load_learning_overlay(&path).unwrap_or(json!({}));
    GraphContext::with_index(graph, index)
}
pub fn communities(g: &Graph) -> Result<Vec<(i64, Vec<usize>)>> {
    let mut out = Vec::<(i64, Vec<usize>)>::new();
    for (i, n) in g.nodes.iter().enumerate() {
        let Some(v) = n.attributes.get("community").filter(|v| !v.is_null()) else {
            continue;
        };
        let cid = v
            .as_i64()
            .or_else(|| v.as_f64().map(|n| n as i64))
            .or_else(|| v.as_str()?.parse().ok())
            .ok_or("invalid community ID")?;
        if let Some((_, ns)) = out.iter_mut().find(|(c, _)| *c == cid) {
            ns.push(i);
        } else {
            out.push((cid, vec![i]));
        }
    }
    Ok(out)
}
pub struct GraphContext {
    pub graph: Graph,
    pub index: SearchIndex,
    pub communities: Vec<(i64, Vec<usize>)>,
}
impl GraphContext {
    pub fn new(graph: Graph) -> Result<Self> {
        let index = SearchIndex::new(&graph);
        Self::with_index(graph, index)
    }
    /// A context for `graph` with an index already built for it.
    pub fn with_index(graph: Graph, index: SearchIndex) -> Result<Self> {
        let communities = communities(&graph)?;
        Ok(Self {
            graph,
            index,
            communities,
        })
    }
}
#[derive(PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
}
impl From<fs::Metadata> for FileStamp {
    fn from(meta: fs::Metadata) -> Self {
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
        }
    }
}
#[derive(PartialEq, Eq)]
struct ContextStamp {
    graph: FileStamp,
    learning: Option<FileStamp>,
}
struct Entry {
    path: PathBuf,
    key: ContextStamp,
    context: Arc<GraphContext>,
}
#[derive(Default)]
struct CacheState {
    entries: VecDeque<Entry>,
    pinned: BTreeMap<PathBuf, Entry>,
    /// Paths (and whether pinned) whose context is being rebuilt outside
    /// the lock: one build per path at a time (Graphify 0.9.120, #5177).
    loading: BTreeSet<(PathBuf, bool)>,
}
/// Ends a build in [`CacheState::loading`] and wakes its waiters, also
/// when the build panics.
struct Landing<'a> {
    cache: &'a GraphContextCache,
    flight: &'a (PathBuf, bool),
}
impl Drop for Landing<'_> {
    fn drop(&mut self) {
        let mut state = self.cache.state.lock().unwrap_or_else(|e| e.into_inner());
        state.loading.remove(self.flight);
        self.cache.built.notify_all();
    }
}
pub struct GraphContextCache {
    max: usize,
    state: Mutex<CacheState>,
    /// Signalled whenever a build in `loading` ends.
    built: Condvar,
}
impl GraphContextCache {
    pub fn new(max: usize) -> Self {
        Self {
            max: max.max(1),
            state: Mutex::new(CacheState::default()),
            built: Condvar::new(),
        }
    }
    fn stamp(path: &Path) -> Result<ContextStamp> {
        stored_paths::check_graph_file(path)?;
        let meta = path
            .metadata()
            .map_err(|e| format!("graph.json not found: {}: {e}", path.display()))?;
        let learning = path.with_file_name(crate::reflect::LEARNING_SIDECAR_NAME);
        // Beside a graph outside an output folder, a link to another machine
        // counts as no sidecar.
        let learning = if crate::fsutil::chosen_folder_leads_away(&learning) {
            None
        } else {
            match learning.metadata() {
                Ok(meta) => Some(meta.into()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            }
        };
        Ok(ContextStamp {
            graph: meta.into(),
            learning,
        })
    }
    /// The context of `path`, rebuilt when graph.json or its learning
    /// sidecar changed. The rebuild runs outside the lock, so it never
    /// stalls a request for another graph; while one is in flight for this
    /// path, a caller holding an older context gets that one back at once,
    /// and a caller with none waits for the build instead of starting a
    /// second one (Graphify 0.9.120, #5177).
    pub fn load(&self, path: &Path, pinned: bool) -> Result<Arc<GraphContext>> {
        let path = crate::extractors::resolution::resolved(path);
        let flight = (path.clone(), pinned);
        loop {
            let key = Self::stamp(&path)?;
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let current = if pinned {
                state
                    .pinned
                    .get(&path)
                    .map(|e| (e.key == key, e.context.clone()))
            } else if let Some(i) = state.entries.iter().position(|e| e.path == path)
                && let Some(entry) = state.entries.remove(i)
            {
                let found = (entry.key == key, entry.context.clone());
                state.entries.push_back(entry);
                Some(found)
            } else {
                None
            };
            if let Some((true, context)) = current {
                return Ok(context);
            }
            if state.loading.contains(&flight) {
                if let Some((_, stale)) = current {
                    return Ok(stale);
                }
                let state = self
                    .built
                    .wait_while(state, |s| s.loading.contains(&flight))
                    .unwrap_or_else(|e| e.into_inner());
                drop(state);
                // The build waited on may be for an older write, or may have
                // failed: look again.
                continue;
            }
            state.loading.insert(flight.clone());
            drop(state);
            let landing = Landing {
                cache: self,
                flight: &flight,
            };
            // A failed build ends the flight through `landing`; a good one
            // is stored before the flight ends, so the callers it wakes find
            // it rather than start a build of their own.
            let context = Arc::new(load_context(&path)?);
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let entry = Entry {
                path: path.clone(),
                key,
                context: context.clone(),
            };
            if pinned {
                state.pinned.insert(path, entry);
            } else {
                state.entries.retain(|e| e.path != path);
                state.entries.push_back(entry);
                while state.entries.len() > self.max {
                    state.entries.pop_front();
                }
            }
            state.loading.remove(&flight);
            self.built.notify_all();
            drop(state);
            std::mem::forget(landing);
            return Ok(context);
        }
    }
    pub fn cached_paths(&self) -> Vec<PathBuf> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .iter()
            .map(|e| e.path.clone())
            .collect()
    }
}
pub fn max_contexts() -> usize {
    std::env::var("GRAPHICLE_MAX_CONTEXTS")
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .map(|n| n.max(1) as usize)
        .unwrap_or(8)
}
pub fn community_header(cid: i64, name: Option<&Value>) -> String {
    let base = format!("Community {cid}");
    if let Some(name) = name.filter(|v| crate::build::truthy(v)) {
        let clean = sanitize(&string(name));
        if !clean.is_empty() && clean != base {
            return format!("{base} — {clean}");
        }
    }
    base
}
pub fn tools_list() -> Value {
    let mut tools = CONSTANTS["tools"].clone();
    // Opt-in (`serve --retrieval`): the default list is Graphify's.
    if crate::retrieve::enabled()
        && let Some(list) = tools.as_array_mut()
    {
        list.push(crate::retrieve::tool());
    }
    tools
}
pub fn resources_list() -> Value {
    json!([
 {"uri":"graphicle-graph://report","name":"Graph Report","description":"Full GRAPH_REPORT.md","mimeType":"text/markdown"},
 {"uri":"graphicle-graph://stats","name":"Graph Stats","description":"Node/edge/community counts and confidence breakdown","mimeType":"text/plain"},
 {"uri":"graphicle-graph://god-nodes","name":"God Nodes","description":"Top 10 most-connected nodes","mimeType":"text/plain"},
 {"uri":"graphicle-graph://surprises","name":"Surprising Connections","description":"Cross-community surprising connections","mimeType":"text/plain"},
 {"uri":"graphicle-graph://audit","name":"Confidence Audit","description":"EXTRACTED/INFERRED/AMBIGUOUS edge breakdown","mimeType":"text/plain"},
 {"uri":"graphicle-graph://questions","name":"Suggested Questions","description":"Suggested questions for this codebase","mimeType":"text/plain"}])
}
/// Which commit the graph was built from and whether HEAD has moved on
/// (Graphify 0.9.80, #3354): an MCP client cannot stat graph.json, so this is
/// its only staleness signal. HEAD is read from the repository holding the
/// graph; without git or a repository only the commit is named. Empty when the
/// graph records no commit.
fn build_commit_line(g: &Graph, path: Option<&Path>) -> String {
    let Some(commit) = g
        .attributes
        .get("_built_at_commit")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return String::new();
    };
    let dir = path
        .and_then(Path::parent)
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let short = |s: &str| s.chars().take(7).collect::<String>();
    match crate::export::git_head(Some(dir)).filter(|h| !h.is_empty()) {
        None => format!("Built at commit: {commit}\n"),
        Some(head) if head == commit => format!("Built at commit: {commit} (matches HEAD)\n"),
        Some(head) => format!(
            "Built at commit: {commit}\nHEAD is {}, graph built at {}: graph may be stale\n",
            short(&head),
            short(commit)
        ),
    }
}
/// The `graph_stats` tool and the stats resource, or with `audit` the audit
/// resource; `path` is the graph's file, whose repository the stats compare
/// the build commit with.
pub fn graph_stats(ctx: &GraphContext, audit: bool, path: Option<&Path>) -> String {
    let mut counts = BTreeMap::<String, usize>::new();
    for (_, _, e) in ctx.graph.iter_edges() {
        *counts
            .entry(
                e.attributes
                    .get("confidence")
                    .map(string)
                    .unwrap_or("EXTRACTED".into()),
            )
            .or_default() += 1;
    }
    let total = ctx.graph.edge_count().max(1);
    let mut out = if audit {
        format!("Total edges: {total}\n")
    } else {
        format!(
            "Nodes: {}\nEdges: {}\nCommunities: {}\n",
            ctx.graph.nodes.len(),
            ctx.graph.edge_count(),
            ctx.communities.len()
        )
    };
    for key in ["EXTRACTED", "INFERRED", "AMBIGUOUS"] {
        let count = counts.get(key).copied().unwrap_or(0);
        let pct = (count as f64 / total as f64 * 100.0).round_ties_even() as i64;
        out.push_str(&if audit {
            format!("{key}: {count} ({pct}%)\n")
        } else {
            format!("{key}: {pct}%\n")
        });
    }
    if !audit {
        out.push_str(&build_commit_line(&ctx.graph, path));
    }
    out
}
/// `_safe_int_arg` (Graphify 0.9.125, 18fd7eab): an integer tool argument;
/// null is the default, an integer string or a finite number counts (a
/// number truncated), and a boolean or any other value is the structured
/// error the tool returns. The result is clamped to `min`/`max`.
fn int_arg(
    args: &Value,
    key: &str,
    default: i64,
    min: Option<i64>,
    max: Option<i64>,
) -> std::result::Result<i64, String> {
    let error = || format!("error: {key} must be an integer");
    let value = match &args[key] {
        Value::Null => default,
        Value::Number(n) => n
            .as_i64()
            .or_else(|| {
                n.as_f64()
                    .filter(|f| f.is_finite())
                    .map(|f| f.trunc() as i64)
            })
            .ok_or_else(error)?,
        Value::String(s) => crate::llm_config::parse_integer(s).ok_or_else(error)?,
        _ => return Err(error()),
    };
    let value = min.map_or(value, |min| value.max(min));
    Ok(max.map_or(value, |max| value.min(max)))
}
pub fn call_graph_tool(
    ctx: &GraphContext,
    name: &str,
    args: &Value,
    path: Option<&Path>,
) -> Result<String> {
    let g = &ctx.graph;
    // `_int_arg` (Graphify 0.9.123, 370dc1b0): null is the default, and
    // the budget and depth are clamped; a malformed or boolean value is a
    // structured error where upstream checks it (`_safe_int_arg`, Graphify
    // 0.9.125, 18fd7eab).
    let budget_arg = int_arg(args, "token_budget", 2000, Some(1), None);
    let node_query = || {
        ["label", "node_id", "id"]
            .into_iter()
            .map(|key| &args[key])
            .find(|value| crate::build::truthy(value))
            .map(string)
            .unwrap_or_default()
    };
    match name {
        "query_graph" => {
            // A missing or non-string question is a structured error
            // (Graphify 0.9.131, #6041).
            let Some(q) = args["question"].as_str() else {
                return Ok("error: question must be a string".into());
            };
            let mode = args["mode"].as_str().unwrap_or("bfs");
            let depth = match int_arg(args, "depth", 3, Some(1), Some(6)) {
                Ok(depth) => depth,
                Err(e) => return Ok(e),
            };
            let budget = match budget_arg {
                Ok(budget) => budget,
                Err(e) => return Ok(e),
            };
            let filters = args["context_filter"]
                .as_array()
                .into_iter()
                .flatten()
                .map(string)
                .collect::<Vec<_>>();
            // Explicit start nodes, as `query --seed` (Graphify 0.9.120, #5254).
            let seeds = match &args["seeds"] {
                Value::Null => None,
                Value::String(s) => Some(vec![s.clone()]),
                Value::Array(items) => Some(
                    items
                        .iter()
                        .map(|s| s.as_str().map(str::to_string))
                        .collect::<Option<Vec<_>>>()
                        .unwrap_or_default(),
                ),
                _ => Some(vec![]),
            };
            if seeds
                .as_ref()
                .is_some_and(|s| s.is_empty() || s.iter().any(|x| x.trim().is_empty()))
                && !matches!(&args["seeds"], Value::Array(a) if a.is_empty())
            {
                return Ok(
                    "error: seeds must be a list of non-empty strings (node id, label or file path)"
                        .into(),
                );
            }
            let seeds = seeds.filter(|s| !s.is_empty());
            // `demote_docs` false for a docs-first corpus (Graphify 0.9.106,
            // #5084).
            let demote_docs = match &args["demote_docs"] {
                Value::Bool(b) => *b,
                Value::String(s) => !matches!(s.to_lowercase().as_str(), "false" | "0" | "no"),
                _ => true,
            };
            let root = path.map(crate::cli_commands::graph_root_for);
            let start = Instant::now();
            let output = query_text(
                g,
                &ctx.index,
                q,
                crate::serve_text::QueryOptions {
                    mode,
                    depth,
                    budget,
                    filters: &filters,
                    path: path.and_then(Path::to_str),
                    seeds: seeds.as_deref(),
                    seed_root: seeds.as_ref().and(root.as_deref()),
                    demote_docs,
                },
            )?;
            crate::querylog::log_query(
                &json!({"kind":"mcp_query","question":q,"corpus":path,"result":output,"duration_ms":start.elapsed().as_secs_f64()*1000.0,"extra":{"mode":mode,"depth":depth,"token_budget":budget}}),
            );
            Ok(output)
        }
        // Reverse traversal over MCP, as `affected` (Graphify 0.9.120, #5254).
        "affected" => {
            let Some(target) = args["target"].as_str().filter(|t| !t.trim().is_empty()) else {
                return Ok("Provide a target (node id, label or file path).".into());
            };
            // The shared integer rule (`_safe_int_arg`, Graphify 0.9.131,
            // #6042): a boolean is no depth.
            let depth = match int_arg(args, "depth", 2, Some(1), Some(6)) {
                Ok(depth) => depth,
                Err(e) => return Ok(e),
            };
            let relations = match &args["relations"] {
                Value::Null => None,
                Value::String(s) => Some(vec![s.clone()]),
                Value::Array(items) => match items
                    .iter()
                    .map(|r| r.as_str().map(str::to_string))
                    .collect::<Option<Vec<_>>>()
                {
                    Some(r) => Some(r),
                    None => return Ok("error: relations must be a list of strings".into()),
                },
                _ => return Ok("error: relations must be a list of strings".into()),
            };
            let relations = relations.filter(|r| !r.is_empty()).unwrap_or_else(|| {
                crate::affected::DEFAULT_AFFECTED_RELATIONS
                    .iter()
                    .map(|s| s.to_string())
                    .collect()
            });
            let root = path.map(crate::cli_commands::graph_root_for);
            crate::affected::format_affected(g, target, &relations, depth, root.as_deref())
        }
        "get_node" => {
            // The query keeps its case: an exact spelling settles a tie
            // that is only case (Graphify 0.9.98).
            let query = node_query();
            if query.is_empty() {
                return Ok(
                    "Provide a node label or id (accepted keys: label, node_id, id).".into(),
                );
            }
            let i = match serve_find::resolve(g, &ctx.index, &query) {
                Ok(i) => i,
                Err(e) => return Ok(e),
            };
            let get = |k| g.nodes[i].attributes.get(k).map(string).unwrap_or_default();
            let mut lines = vec![
                format!("Node: {}", label_text(g, i)),
                format!("  ID: {}", sanitize(&id(g, i))),
                format!(
                    "  Source: {} {}",
                    sanitize(&get("source_file")),
                    sanitize(&get("source_location"))
                ),
            ];
            if crate::build::truthy(field(g, i, "definition_file")) {
                lines.push(format!(
                    "  Defined in: {} {}",
                    sanitize(&get("definition_file")),
                    sanitize(&get("definition_location"))
                ));
            }
            if crate::sections::is_section_node(&crate::sections::node_value(g, i)) {
                lines.push("  Section: get_section returns this Markdown section's text".into());
            }
            let community = if crate::build::truthy(field(g, i, "community_name")) {
                get("community_name")
            } else {
                get("community")
            };
            lines.extend([
                format!("  Type: {}", sanitize(&get("file_type"))),
                format!("  Community: {}", sanitize(&community)),
                format!("  Degree: {}", degrees(g)[i]),
            ]);
            let attrs = field(g, i, "attributes");
            if attrs.as_object().is_some_and(|m| !m.is_empty()) {
                let mut raw = json_text(&crate::extract_normalize::canonical(attrs), None, true);
                if raw.chars().count() > 1000 {
                    raw = format!("{}...", cut(&raw, 997));
                }
                lines.push(format!(
                    "  Attributes: {}",
                    raw.chars()
                        .filter(|c| *c > '\x1f' && *c != '\x7f')
                        .collect::<String>()
                ));
            }
            Ok(lines.join("\n"))
        }
        // The text of a Markdown section (Graphify 0.9.110, 0391b037).
        "get_section" => {
            let query = node_query();
            if query.is_empty() {
                return Ok(
                    "Provide a node label or id (accepted keys: label, node_id, id).".into(),
                );
            }
            let i = match crate::sections::resolve_section_query(g, &ctx.index, &query) {
                Ok(i) => i,
                Err(e) => return Ok(e),
            };
            let max_chars = match int_arg(
                args,
                "max_chars",
                crate::sections::DEFAULT_MAX_CHARS as i64,
                Some(1),
                None,
            ) {
                Ok(n) => n as usize,
                Err(e) => return Ok(e),
            };
            let Some(path) = path else {
                return Ok("No graph file to read sections against.".into());
            };
            let node = crate::sections::node_value(g, i);
            match crate::sections::read_section(
                &node,
                &crate::sections::section_root(path),
                max_chars,
            ) {
                Ok(section) => Ok(crate::sections::format_section(
                    &section,
                    &sanitize(&label(g, i)),
                )),
                Err(reason) => Ok(sanitize(&reason)),
            }
        }
        "get_neighbors" => {
            let budget = match budget_arg {
                Ok(budget) => budget,
                Err(e) => return Ok(e),
            };
            let query = node_query();
            if query.is_empty() {
                return Ok(
                    "Provide a node label or id (accepted keys: label, node_id, id).".into(),
                );
            }
            let i = match serve_find::resolve(g, &ctx.index, &query) {
                Ok(i) => i,
                Err(e) => return Ok(e),
            };
            let filter = args["relation_filter"]
                .as_str()
                .unwrap_or("")
                .to_lowercase();
            let mut lines = vec![format!("Neighbors of {}:", label_text(g, i))];
            lines.extend(neighbor_lines(g, i, &filter));
            Ok(cut_lines(
                &lines,
                budget,
                "Narrow with relation_filter or use get_node for a specific symbol",
            ))
        }
        "get_community" => {
            // Graphify 0.9.125 (18fd7eab): a missing, boolean or malformed
            // id is a structured error.
            let cid = match &args["community_id"] {
                Value::Null | Value::Bool(_) => None,
                _ => int_arg(args, "community_id", 0, None, None).ok(),
            };
            let Some(cid) = cid else {
                return Ok("error: community_id must be an integer".into());
            };
            let budget = match budget_arg {
                Ok(budget) => budget,
                Err(e) => return Ok(e),
            };
            let Some((_, ns)) = ctx
                .communities
                .iter()
                .find(|(id, _)| *id == cid)
                .filter(|(_, ns)| !ns.is_empty())
            else {
                return Ok(format!("Community {cid} not found."));
            };
            let mut lines = vec![format!(
                "{} ({} nodes):",
                community_header(cid, g.nodes[ns[0]].attributes.get("community_name")),
                ns.len()
            )];
            lines.extend(ns.iter().map(|i| {
                format!(
                    "  {} [{}]",
                    label_text(g, *i),
                    sanitize(&text(field(g, *i, "source_file")))
                )
            }));
            Ok(cut_lines(
                &lines,
                budget,
                "Raise token_budget or use get_node for specific members",
            ))
        }
        // Graphify 0.9.123 (867fff72, b1233c92): a bool is no integer;
        // null takes the default.
        "import_cycles" => {
            let int = |key: &str, default: i64, min: i64| -> std::result::Result<i64, String> {
                match &args[key] {
                    Value::Null => Ok(default),
                    Value::Number(n) => n
                        .as_i64()
                        .or_else(|| {
                            n.as_f64()
                                .filter(|f| f.is_finite())
                                .map(|f| f.trunc() as i64)
                        })
                        .map(|v| v.max(min))
                        .ok_or_else(|| format!("error: {key} must be an integer")),
                    Value::String(s) => s
                        .trim()
                        .parse::<i64>()
                        .map(|v| v.max(min))
                        .map_err(|_| format!("error: {key} must be an integer")),
                    _ => Err(format!("error: {key} must be an integer")),
                }
            };
            let max_len = match int("max_cycle_length", 5, 1) {
                Ok(v) => v,
                Err(e) => return Ok(e),
            };
            let top = match int("top_n", 20, 0) {
                Ok(v) => v,
                Err(e) => return Ok(e),
            };
            let found = crate::analyze::find_import_cycles(g, max_len, top)?;
            Ok(crate::analyze::format_import_cycles_text(&found))
        }
        "god_nodes" => {
            // Graphify 0.9.125 (18fd7eab): a malformed percentile or top_n is
            // a structured error.
            let percentile = match &args["exclude_hubs_percentile"] {
                Value::Null => None,
                Value::Number(n) => n.as_f64(),
                Value::String(s) => match s.trim().parse::<f64>() {
                    Ok(v) => Some(v),
                    Err(_) => return Ok("error: exclude_hubs_percentile must be a number".into()),
                },
                _ => return Ok("error: exclude_hubs_percentile must be a number".into()),
            };
            if percentile.is_some_and(|p| !p.is_finite()) {
                return Ok("error: exclude_hubs_percentile must be a finite number".into());
            }
            // Graphify 0.9.131 (#6037).
            if percentile.is_some_and(|p| !(0.0..=100.0).contains(&p)) {
                return Ok("error: exclude_hubs_percentile must be between 0 and 100".into());
            }
            let top_n = match int_arg(args, "top_n", 10, Some(0), None) {
                Ok(n) => n,
                Err(e) => return Ok(e),
            };
            let ns = crate::analyze::god_nodes(g, top_n, percentile)?;
            let mut lines = vec!["God nodes (most connected):".into()];
            lines.extend(ns.iter().enumerate().map(|(i, n)| {
                format!(
                    "  {}. {} - {} edges",
                    i + 1,
                    text(&n["label"]),
                    string(&n["degree"])
                )
            }));
            Ok(lines.join("\n"))
        }
        "graph_stats" => Ok(graph_stats(ctx, false, path)),
        "shortest_path" => serve_find::shortest_path(g, &ctx.index, args),
        "list_prs" | "get_pr_impact" | "triage_prs" => {
            // Without --repo, gh resolves the repository from its working
            // folder: the graph's project, not this server's (Graphify
            // 0.9.123, e453e0fa, #5535). A network path is never used.
            let cwd = (!crate::build::truthy(&args["repo"]))
                .then(|| path.map(crate::cli_commands::graph_root_for))
                .flatten()
                .filter(|root| !crate::fsutil::is_unc_like(root) && root.is_dir());
            crate::serve_prs::call(g, name, args, &crate::prs::NativeCommands { cwd })
        }
        _ => Ok(format!("Unknown tool: {name}")),
    }
}
/// The report beside the served graph, for the `report` resource: the file
/// Graphicle writes there ([`stored_paths::read_own`]), at most 10 MiB, with
/// the credentials it may quote masked.
fn report_text(folder: &Path) -> String {
    let path = folder.join("GRAPH_REPORT.md");
    match stored_paths::read_own(&path, security::MAX_TEXT_BYTES as u64)
        .and_then(|bytes| String::from_utf8(bytes).map_err(std::io::Error::other))
    {
        Ok(text) => security::redact_secrets(&text),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            format!("GRAPH_REPORT.md is {error}; open the file instead.")
        }
        Err(_) => format!(
            "GRAPH_REPORT.md not found. Run {} extract first.",
            crate::cli::program()
        ),
    }
}
pub struct Server {
    pub default_graph: PathBuf,
    pub cache: GraphContextCache,
    /// `serve --watch`: the default graph is served from memory and kept current.
    pub live: Option<Arc<crate::serve_live::LiveGraph>>,
    /// Explicit operator-configured allowlist of additional project or graph paths.
    pub allowed_projects: Vec<PathBuf>,
}
impl Server {
    pub fn new(path: &Path) -> Self {
        let default_graph = crate::extractors::resolution::resolved(path);
        let cache = GraphContextCache::new(max_contexts());
        let _ = cache.load(&default_graph, true);
        Self {
            default_graph,
            cache,
            live: None,
            allowed_projects: Vec::new(),
        }
    }
    /// A server whose default graph is the resident, self-updating `live` graph.
    pub fn with_live(live: Arc<crate::serve_live::LiveGraph>) -> Self {
        Self {
            default_graph: live.graph_path().to_path_buf(),
            cache: GraphContextCache::new(max_contexts()),
            live: Some(live),
            allowed_projects: Vec::new(),
        }
    }
    pub fn with_allowed_projects(mut self, projects: impl IntoIterator<Item = PathBuf>) -> Self {
        self.allowed_projects = projects.into_iter().collect();
        self
    }
    pub fn select(&self, project: Option<&str>) -> Result<(PathBuf, Arc<GraphContext>)> {
        let project = project.filter(|s| !s.is_empty());
        // A client may name only the served project or an explicitly
        // configured allowlist project, never a folder on another machine
        // (GHSA-g6c9-j4vm-mwq4).
        if let Some(project) = project
            && !Home::of(self.default_graph.parent().unwrap_or(Path::new("")))
                .admits(Path::new(project))
        {
            return Err(format!(
                "project_path {project} is on another machine; start the server in that \
                 project, or with its graph file"
            )
            .into());
        }
        let path = match project {
            None => self.default_graph.clone(),
            Some(p) => {
                let project_path = Path::new(p);
                if crate::fsutil::is_unc_like(project_path) {
                    return Err("project_path cannot be a network path".into());
                }
                let candidate = crate::extractors::resolution::resolved(
                    &project_path
                        .join(paths::OUT_DIR.as_str())
                        .join("graph.json"),
                );
                let is_default = crate::fsutil::path_key(&candidate)
                    == crate::fsutil::path_key(&self.default_graph);
                let in_allowlist = self.allowed_projects.iter().any(|allowed| {
                    let allowed_graph = crate::extractors::resolution::resolved(
                        &allowed.join(paths::OUT_DIR.as_str()).join("graph.json"),
                    );
                    let allowed_direct = crate::extractors::resolution::resolved(allowed);
                    crate::fsutil::path_key(&candidate) == crate::fsutil::path_key(&allowed_graph)
                        || crate::fsutil::path_key(&candidate)
                            == crate::fsutil::path_key(&allowed_direct)
                });
                if !is_default && !in_allowlist {
                    return Err("project_path is outside the served graph".into());
                }
                candidate
            }
        };
        if let Some(live) = self.live.as_ref().filter(|_| path == self.default_graph) {
            return Ok((path, live.context()));
        }
        let ctx = self.cache.load(&path, path == self.default_graph)?;
        Ok((path, ctx))
    }
    pub fn call_tool(&self, name: &str, args: &Value) -> Result<String> {
        let (path, ctx) = self.select(args["project_path"].as_str())?;
        if name == "retrieve_context" && crate::retrieve::enabled() {
            return crate::retrieve::call(&ctx.graph, &ctx.index, args, Some(&path));
        }
        call_graph_tool(&ctx, name, args, Some(&path))
    }
    pub fn resource(&self, uri: &str) -> Result<String> {
        // The report is a file beside the server's own default graph: it is
        // read without a graph loaded. Every other resource needs the graph,
        // and a missing or unreadable one is a message, not a protocol
        // error (Graphify 0.9.131, #6101).
        if uri == "graphicle-graph://report" {
            return Ok(report_text(
                self.default_graph.parent().unwrap_or(Path::new(".")),
            ));
        }
        let Ok((path, ctx)) = self.select(None) else {
            return Ok(format!(
                "No graph loaded. Run {} extract to generate {}/graph.json first.",
                crate::cli::program(),
                paths::OUT_DIR_NAME.as_str()
            ));
        };
        let g = &ctx.graph;
        let comms = ctx
            .communities
            .iter()
            .map(|(cid, ns)| (*cid, ns.iter().map(|i| g.nodes[*i].id.clone()).collect()))
            .collect::<Vec<_>>();
        match uri {
            "graphicle-graph://report" => Ok(report_text(path.parent().unwrap())),
            "graphicle-graph://stats" => Ok(graph_stats(&ctx, false, Some(&path))),
            "graphicle-graph://audit" => Ok(graph_stats(&ctx, true, Some(&path))),
            "graphicle-graph://god-nodes" => {
                call_graph_tool(&ctx, "god_nodes", &json!({"top_n":10}), Some(&path))
            }
            "graphicle-graph://surprises" => {
                let s = crate::analyze::surprising_connections(g, &comms, 10)?;
                if s.is_empty() {
                    return Ok("No surprising connections found.".into());
                }
                let mut lines = vec!["Surprising cross-community connections:".into()];
                lines.extend(s.iter().map(|s| {
                    format!(
                        "  {} <-> {} [{}]",
                        text(&s["source"]),
                        text(&s["target"]),
                        text(&s["relation"])
                    )
                }));
                Ok(lines.join("\n"))
            }
            "graphicle-graph://questions" => {
                let labels = stored_paths::read_own(
                    &path.parent().unwrap().join(".graphicle_labels.json"),
                    security::max_graph_file_bytes(),
                )
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_else(|| {
                    ctx.communities
                        .iter()
                        .map(|(cid, _)| (cid.to_string(), json!(format!("Community {cid}"))))
                        .collect()
                });
                let qs = crate::analyze::suggest_questions(g, &comms, &labels, 10)?;
                if qs.is_empty() {
                    return Ok("No suggested questions available.".into());
                }
                let mut lines = vec!["Suggested questions:".into()];
                lines.extend(qs.iter().map(|q| {
                    format!(
                        "  - {}",
                        if q.is_object() {
                            text(&q["question"])
                        } else {
                            string(q)
                        }
                    )
                }));
                Ok(lines.join("\n"))
            }
            _ => Err(format!("Unknown resource: {uri}").into()),
        }
    }
    pub fn rpc(&self, r: &Value) -> Option<Value> {
        if !r.is_object()
            || r["jsonrpc"] != "2.0"
            || !r["method"].is_string()
            || r.get("id")
                .is_some_and(|id| !(id.is_string() || id.is_number() || id.is_null()))
            || r.get("params").is_some_and(|params| !params.is_object())
        {
            return Some(
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid Request"}}),
            );
        }
        let id = r.get("id")?.clone();
        let method = r["method"].as_str().unwrap_or("");
        let p = &r["params"];
        // An agent reads the answers, and its terminal shows them: they are
        // cleaned as the program's own output is.
        use crate::terminal_text::plain;
        let result:Result<Value>=match method{
            "initialize"=>Ok(json!({"protocolVersion":protocol_version(&p["protocolVersion"]),"capabilities":{"tools":{},"resources":{}},"serverInfo":{"name":"graphicle-graph","version":crate::VERSION}})),"ping"=>Ok(json!({})),"tools/list"=>Ok(json!({"tools":tools_list()})),"resources/list"=>Ok(json!({"resources":resources_list()})),"resources/templates/list"=>Ok(json!({"resourceTemplates":[]})),
            "tools/call"=>{let name=p["name"].as_str().unwrap_or("");match self.call_tool(name,&p["arguments"]){Ok(t)=>Ok(json!({"content":[{"type":"text","text":plain(&t)}]})),Err(e)=>Ok(json!({"isError":(["list_prs","get_pr_impact","triage_prs"].contains(&name)),"content":[{"type":"text","text":plain(&format!("Error executing {name}: {e}"))}]}))}},
            "resources/read"=>self.resource(p["uri"].as_str().unwrap_or("")).map(|s|json!({"contents":[{"uri":p["uri"],"mimeType":if p["uri"].as_str().is_some_and(|s|s.starts_with("graphicle-graph://report")){"text/markdown"}else{"text/plain"},"text":plain(&s)}]})),
            _=>return Some(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":format!("Method not found: {method}")}}))
        };
        Some(match result {
            Ok(v) => json!({"jsonrpc":"2.0","id":id,"result":v}),
            Err(e) => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":e}}),
        })
    }
}
/// MCP protocol versions this server speaks.
const PROTOCOL_VERSIONS: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
/// The protocol version an `initialize` reply names: the client's when this
/// server speaks it, else this server's own, as the MCP lifecycle asks (and
/// as Graphify's server, on the MCP Python SDK, answers). A version the
/// server does not know is never echoed back as agreed.
fn protocol_version(requested: &Value) -> &'static str {
    requested
        .as_str()
        .and_then(|asked| PROTOCOL_VERSIONS.iter().find(|known| **known == asked))
        .copied()
        .unwrap_or("2025-06-18")
}
pub fn stdio(path: &Path) -> Result<()> {
    serve_stdio(&Server::new(path))
}
/// MCP over stdio for an already constructed server (`serve --watch`).
pub fn serve_stdio(server: &Server) -> Result<()> {
    let stdin = std::io::stdin();
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    stdio_with_io(
        server,
        &mut stdin.lock(),
        &mut out,
        crate::protocol::MAX_MESSAGE_BYTES,
    )
}
pub(crate) fn stdio_with_io(
    server: &Server,
    input: &mut impl BufRead,
    out: &mut impl Write,
    limit: usize,
) -> Result<()> {
    while let Some(frame) = crate::protocol::read_frame(input, limit)? {
        let reply = match frame {
            Ok(line) if std::str::from_utf8(&line).is_ok_and(|s| s.trim().is_empty()) => continue,
            Ok(line) => match serde_json::from_slice::<Value>(&line) {
                Ok(v) => server.rpc(&v),
                Err(e) => Some(
                    json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":e.to_string()}}),
                ),
            },
            Err(error) => {
                Some(json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":error}}))
            }
        };
        if let Some(reply) = reply {
            let bytes = crate::protocol::encode_json(&reply).or_else(|error| {
                crate::protocol::encode_json(
                    &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":error}}),
                )
            })?;
            if let Err(error) = out
                .write_all(&bytes)
                .and_then(|()| out.write_all(b"\n"))
                .and_then(|()| out.flush())
            {
                if error.kind() == std::io::ErrorKind::BrokenPipe {
                    return Ok(());
                }
                return Err(error.into());
            }
        }
    }
    Ok(())
}
