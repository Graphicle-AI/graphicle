// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/__main__.py, graphify/serve.py
//! Opt-in `serve --watch`: the MCP server keeps its graph resident and applies
//! file changes in memory within a fraction of a second, then runs the normal
//! incremental rebuild in the background so `.graphicle/` (graph.json, the
//! report, communities) catches up. Once changes settle, the served graph is
//! the one loaded from that rebuilt graph.json, so the in-memory patch is only
//! ever a short-lived preview of the rebuild's result.
use crate::{
    Result, build,
    detect::{EncodingWarnings, IgnoreState},
    extract,
    graph::Graph,
    serve::{GraphContext, load_graph},
    watch, watch_paths,
};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

/// Quiet time after the last event before a batch is applied in memory.
const DEBOUNCE: Duration = Duration::from_millis(10);
/// Quiet time before the background incremental rebuild of `.graphicle/`.
const SETTLE: Duration = Duration::from_millis(1200);
/// The longest wait before a failed background rebuild is tried again.
const RETRY_MAX: Duration = Duration::from_secs(60);

/// `f`'s result, a panic in it turned into an error naming `what`: a panic
/// in the live update or the background rebuild is reported and retried
/// like a failure, not left holding the batch it was working on.
fn caught<T>(what: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|panic| {
        let message = panic
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "no message".into());
        Err(crate::Error::from(format!("{what} panicked: {message}")))
    })
}

/// The wait before the background rebuild runs again after `failures`
/// failures in a row: `SETTLE`, doubled for each further failure, at most
/// `RETRY_MAX`. Without it a rebuild that keeps failing would be retried
/// every 100 ms poll.
fn retry_delay(failures: u32) -> Duration {
    SETTLE
        .saturating_mul(1 << failures.saturating_sub(1).min(6))
        .min(RETRY_MAX)
}

#[derive(Default, Debug, Clone)]
pub struct LiveStats {
    pub fast_patches: usize,
    pub exact_rebuilds: usize,
    pub last_error: Option<String>,
}

#[derive(Default)]
struct Pending {
    /// Changes not yet covered by a finished background rebuild.
    exact: BTreeSet<PathBuf>,
    /// Changes seen while a background rebuild was running.
    since_start: BTreeSet<PathBuf>,
    running: bool,
    last_change: Option<Instant>,
    /// Background rebuilds failed in a row, and when the next may run.
    failures: u32,
    retry_at: Option<Instant>,
}

pub struct LiveGraph {
    root: PathBuf,
    project_root: PathBuf,
    out: PathBuf,
    graph_path: PathBuf,
    current: RwLock<Arc<GraphContext>>,
    pending: Mutex<Pending>,
    publish: Mutex<()>,
    ignore: Mutex<IgnoreState>,
    stats: Mutex<LiveStats>,
    /// The resolution context of the served graph (keyed by its address).
    context_cache: Mutex<Option<(usize, ContextCache)>>,
    /// Keep that context between updates (`GRAPHICLE_LIVE_CONTEXT_CACHE=0`
    /// rebuilds it for every update).
    reuse_context: AtomicBool,
}

fn stored_forms(path: &Path, project_root: &Path) -> Vec<String> {
    let mut forms = vec![path.to_string_lossy().into_owned()];
    if let Ok(rel) = path.strip_prefix(project_root) {
        forms.push(rel.to_string_lossy().replace('\\', "/"));
    }
    forms
}

fn attr<'a>(g: &'a Graph, i: usize, key: &str) -> &'a Value {
    g.nodes[i].attributes.get(key).unwrap_or(&Value::Null)
}

/// `build::is_ast_tier` over a node or edge attribute record.
fn ast_tier(attrs: &crate::record::Attributes) -> bool {
    let mut probe = Map::new();
    for key in ["_origin", "source_location"] {
        if let Some(v) = attrs.get(key) {
            probe.insert(key.into(), v.clone());
        }
    }
    build::is_ast_tier(&Value::Object(probe))
}

/// Resolution context from the untouched part of the resident graph: the same
/// AST-tier node and edge fields the incremental rebuild passes to `extract`.
fn context(g: &Graph, touched: &BTreeSet<String>) -> (Vec<Value>, Vec<Value>) {
    context_where(g, |s| !touched.contains(s))
}

/// The resolution context records of every file `keep` accepts.
fn context_where(g: &Graph, keep: impl Fn(&str) -> bool) -> (Vec<Value>, Vec<Value>) {
    let live = |source: &Value| source.as_str().is_some_and(&keep);
    let mut nodes = vec![];
    for (i, node) in g.nodes.iter().enumerate() {
        if node.id.as_str().is_none_or(str::is_empty)
            || !ast_tier(&node.attributes)
            || !live(attr(g, i, "source_file"))
        {
            continue;
        }
        let mut c = json!({"id": node.id});
        for k in ["label", "source_file", "file_type", "type"] {
            c[k] = attr(g, i, k).clone();
        }
        // `--routes`: requests in re-extracted files reach resident routes.
        if attr(g, i, "node_kind") == "route" {
            for k in ["node_kind", "route_method", "route_path"] {
                c[k] = attr(g, i, k).clone();
            }
        }
        for k in crate::watch::CONTEXT_MARKERS {
            // C++ lookup facts are kept even when empty: an empty field
            // table still proves a class body (Graphify 0.9.105).
            let value = attr(g, i, k);
            if build::truthy(value)
                || (k.starts_with("_cpp_") && (value.is_object() || value.is_array()))
            {
                c[k] = attr(g, i, k).clone();
            }
        }
        let mut meta = Map::new();
        if let Some(m) = attr(g, i, "metadata").as_object() {
            for k in [
                "ruby_resolution_schema",
                "ruby_method_kind",
                "ruby_lookup_unsafe",
                "python_opaque_bases",
                "cpp_conditions",
                "ruby_reopened",
                "ruby_external_method_owners",
                // Nested type identity (Graphify 0.9.110, #5185).
                "type_path",
                "namespace",
                "scope_chain",
                "is_nested_type",
                "is_partial",
                "language",
                "kind",
                "module",
                "name",
                "arity",
                // C# overloads (#4584): which one a call's argument count fits.
                "min_arity",
                "variadic",
                "signature",
                // VB cross-file call resolution (Graphify 0.9.126, #4573): an
                // unchanged type keeps its owner, full name and overload arities.
                "owner",
                "full_name",
                "accepted_arities",
            ] {
                if let Some(v) = m.get(k) {
                    meta.insert(k.into(), v.clone());
                }
            }
        }
        if !meta.is_empty() {
            c["metadata"] = Value::Object(meta);
        }
        nodes.push(c);
    }
    let mut edges = vec![];
    for (u, v, e) in g.iter_edges() {
        let relation = e.attributes.get("relation").and_then(Value::as_str);
        // A `references` edge with context `return_type` comes too
        // (Graphify 0.9.96, #4726): it types a method result for member
        // calls in re-extracted files.
        // Go `type_constraint` references complete an unchanged interface's
        // method set (Graphify 0.9.128, c4aa7646).
        let context = e.attributes.get("context").and_then(Value::as_str);
        let return_type = relation == Some("references")
            && matches!(context, Some("return_type" | "type_constraint"));
        let source_file = e.attributes.get("source_file").and_then(Value::as_str);
        let Some(relation) =
            crate::watch::context_relation(relation.unwrap_or(""), source_file.unwrap_or(""))
                .or(return_type.then_some("references"))
        else {
            continue;
        };
        if !ast_tier(&e.attributes)
            || !live(e.attributes.get("source_file").unwrap_or(&Value::Null))
        {
            continue;
        }
        let mut c = json!({"source": g.nodes[u].id, "target": g.nodes[v].id, "relation": relation,
            "source_file": e.attributes.get("source_file").cloned().unwrap_or(Value::Null)});
        // An unconditional include still proves a C++ fold (Graphify
        // 0.9.106, dd8a3148).
        if e.attributes
            .get("_cpp_include_proof")
            .is_some_and(crate::build::truthy)
            && !e
                .attributes
                .get("metadata")
                .and_then(|m| m.get("cpp_conditions"))
                .is_some_and(crate::build::truthy)
        {
            c["_cpp_include_proof"] = json!(true);
        }
        // An include's line maps it to its byte position in the C++
        // type lookup (Graphify 0.9.106, 6edd017f).
        if relation == "imports"
            && let Some(location) = e
                .attributes
                .get("source_location")
                .filter(|v| v.is_string())
        {
            c["source_location"] = location.clone();
        }
        // A package __init__.py's re-exports, for `pkg.Name()` calls
        // (Graphify 0.9.130, #6030).
        if relation == "imports"
            && let Some(names) = e
                .attributes
                .get("_python_reexport_names")
                .filter(|v| v.is_array())
        {
            c["_python_reexport_names"] = names.clone();
        }
        if let Some(context) = context.filter(|_| return_type) {
            c["context"] = json!(context);
        }
        if let Some(m) = e.attributes.get("metadata").and_then(Value::as_object)
            && let Some(sup) = m.get("ruby_superclass_ref").filter(|v| v.is_string())
        {
            c["metadata"] = json!({"ruby_superclass_ref": sup});
            if let Some(scopes) = m
                .get("ruby_lexical_scopes")
                .filter(|v| v.as_array().is_some_and(|a| a.iter().all(Value::is_string)))
            {
                c["metadata"]["ruby_lexical_scopes"] = scopes.clone();
            }
        }
        edges.push(c);
    }
    (nodes, edges)
}

/// The resident graph with `changed` files re-extracted in memory, or `None`
/// when none of the paths affects the code graph. Nodes of changed files are
/// replaced; edges that unchanged files point into them are kept when their
/// endpoint ids survive, as the incremental rebuild's reconciliation does.
/// A patched graph plus what an index needs to follow it: survivors keep
/// their order (`remap[old]` is their new position) and new nodes are appended
/// from `first_new` on. `merged` marks a new record merged into a survivor.
pub struct Patched {
    pub graph: Graph,
    pub remap: Vec<Option<usize>>,
    pub first_new: usize,
    pub merged: bool,
}

/// The resolution context of a whole resident graph (every file), kept
/// between live updates: an update filters out the files it re-extracts
/// instead of rebuilding the records from the graph, then swaps in the
/// records of those files from the patched graph.
#[derive(Default)]
pub struct ContextCache {
    nodes: Vec<Value>,
    edges: Vec<Value>,
}
impl ContextCache {
    pub fn of(g: &Graph) -> Self {
        let (nodes, edges) = context_where(g, |_| true);
        Self { nodes, edges }
    }
    fn without(&self, touched: &BTreeSet<String>) -> (Vec<Value>, Vec<Value>) {
        let keep = |v: &&Value| {
            v.get("source_file")
                .and_then(Value::as_str)
                .is_some_and(|s| !touched.contains(s))
        };
        (
            self.nodes.iter().filter(keep).cloned().collect(),
            self.edges.iter().filter(keep).cloned().collect(),
        )
    }
    /// The context of `patched`, given that only `touched` files changed.
    /// Edges of unchanged files into nodes that are gone go too.
    fn after(mut self, patched: &Graph, touched: &BTreeSet<String>) -> Self {
        let keep = |v: &Value| {
            v.get("source_file")
                .and_then(Value::as_str)
                .is_some_and(|s| !touched.contains(s))
        };
        self.nodes.retain(keep);
        let ids = patched
            .nodes
            .iter()
            .filter_map(|n| n.id.as_str())
            .collect::<std::collections::HashSet<_>>();
        let exists = |v: &Value, k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .is_some_and(|id| ids.contains(id))
        };
        self.edges
            .retain(|e| keep(e) && exists(e, "source") && exists(e, "target"));
        let (nodes, edges) = context_where(patched, |s| touched.contains(s));
        self.nodes.extend(nodes);
        self.edges.extend(edges);
        self
    }
}

pub fn patch(
    g: &Graph,
    watch_root: &Path,
    project_root: &Path,
    changed: &BTreeSet<PathBuf>,
) -> Result<Option<Patched>> {
    patch_with(g, watch_root, project_root, changed, None).map(|p| p.map(|(p, _)| p))
}

/// [`patch`], reading the resolution context from `cache` (built for `g`)
/// and returning the files it re-extracted, so the cache can follow.
pub fn patch_with(
    g: &Graph,
    watch_root: &Path,
    project_root: &Path,
    changed: &BTreeSet<PathBuf>,
    cache: Option<&ContextCache>,
) -> Result<Option<(Patched, BTreeSet<String>)>> {
    // The whole patch runs as a scan of the watched folder: a path on
    // another machine outside it, named by a changed file or the cache, is
    // not looked at by extraction or the passes after it (GHSA-g6c9-j4vm-mwq4).
    let _scan = crate::fsutil::begin_scan(watch_root);
    let mut touched = BTreeSet::new();
    let mut targets = vec![];
    for path in changed {
        let forms = stored_forms(path, project_root);
        let semantic = g.nodes.iter().enumerate().any(|(i, n)| {
            !ast_tier(&n.attributes)
                && attr(g, i, "source_file")
                    .as_str()
                    .is_some_and(|s| forms.iter().any(|f| f == s))
        });
        // A path that is now a link to another machine, or is a sensitive
        // file, counts as removed and is not extracted
        // (GHSA-g6c9-j4vm-mwq4). A link on this computer is read, as in a
        // build.
        if crate::fsutil::may_follow(path)
            && !crate::detect_types::is_sensitive(path)
            && path.is_file()
            && extract::get_extractor(path).is_some()
            && !semantic
        {
            targets.push(path.clone());
        }
        touched.extend(forms);
    }
    let removed = g
        .nodes
        .iter()
        .enumerate()
        .filter(|(i, n)| {
            ast_tier(&n.attributes)
                && attr(g, *i, "source_file")
                    .as_str()
                    .is_some_and(|s| touched.contains(s))
        })
        .map(|(i, _)| i)
        .collect::<BTreeSet<_>>();
    if removed.is_empty() && targets.is_empty() {
        return Ok(None);
    }
    let timing = std::env::var("GRAPHICLE_WATCH_TIMING").is_ok_and(|v| v == "1");
    let mut last = Instant::now();
    let mut mark = |phase: &str| {
        if timing {
            eprintln!(
                "[live timing] {phase}={:.1}ms",
                last.elapsed().as_secs_f64() * 1000.0
            );
            last = Instant::now();
        }
    };
    mark("select");
    let fresh = if targets.is_empty() {
        Graph::new(g.directed, g.multigraph)
    } else {
        let (context_nodes, context_edges) = match cache {
            Some(cache) => cache.without(&touched),
            None => context(g, &touched),
        };
        mark("context");
        let mut extraction = extract::extract(
            &targets,
            &extract::ExtractOptions {
                cache_root: Some(watch_root.to_path_buf()),
                resolution_context_nodes: context_nodes,
                resolution_context_edges: context_edges,
                ..Default::default()
            },
        )?;
        mark("extract");
        if let Some(edges) = extraction.get_mut("edges").and_then(Value::as_array_mut) {
            crate::extractors::evidence::filter_links(edges);
        }
        watch_paths::rebase(&mut extraction, watch_root, project_root);
        watch_paths::relativize(&mut extraction, project_root, Some(watch_root));
        build::build_from_json(
            &mut extraction,
            g.directed,
            None,
            &mut build::Diagnostics::default(),
        )?
    };
    let source_touched = |attrs: &crate::record::Attributes| {
        attrs
            .get("source_file")
            .and_then(Value::as_str)
            .is_some_and(|s| touched.contains(s))
    };
    let mut kept = vec![];
    for (u, v, e) in g.iter_edges() {
        if removed.contains(&u) != removed.contains(&v) && !source_touched(&e.attributes) {
            kept.push((
                g.nodes[u].id.clone(),
                g.nodes[v].id.clone(),
                g.multigraph.then(|| e.key.to_value()),
                e.attributes.clone(),
            ));
        }
    }
    mark("build_fresh");
    let mut out = g.clone();
    mark("clone");
    let removed_ids = removed
        .iter()
        .map(|i| g.nodes[*i].id.clone())
        .collect::<Vec<_>>();
    out.remove_nodes_from(&removed_ids)?;
    let mut next = 0;
    let remap = (0..g.nodes.len())
        .map(|i| {
            (!removed.contains(&i)).then(|| {
                next += 1;
                next - 1
            })
        })
        .collect::<Vec<_>>();
    let first_new = out.node_count();
    let mut merged = false;
    for node in fresh.nodes() {
        // Stubs of context nodes must not overwrite the resident records.
        let exists = out.node_index(&node.id).is_some();
        if !exists || source_touched(&node.attributes) {
            merged |= exists;
            out.add_node(node.id.clone(), node.attributes.clone())?;
        }
    }
    let mut add = |u: Value, v: Value, key: Option<Value>, attrs: crate::record::Attributes| {
        if out.node_index(&u).is_some() && out.node_index(&v).is_some() {
            out.add_edge(u, v, key, attrs).map(|_| ())
        } else {
            Ok(())
        }
    };
    for (u, v, e) in fresh.iter_edges() {
        add(
            fresh.nodes[u].id.clone(),
            fresh.nodes[v].id.clone(),
            fresh.multigraph.then(|| e.key.to_value()),
            e.attributes.clone(),
        )?;
    }
    for (u, v, key, attrs) in kept {
        add(u, v, key, attrs)?;
    }
    mark("splice");
    Ok(Some((
        Patched {
            graph: out,
            remap,
            first_new,
            merged,
        },
        touched,
    )))
}

impl LiveGraph {
    /// Serve `graph_path` for the repository at `root`.
    pub fn new(graph_path: &Path, root: &Path) -> Result<Arc<Self>> {
        crate::stored_paths::choose_folder(root);
        let graph_path = crate::extractors::resolution::resolved(graph_path);
        let root = crate::extractors::resolution::resolved(root);
        let out = graph_path
            .parent()
            .ok_or("graph.json has no parent directory")?
            .to_path_buf();
        // The paths the output folder records (`.graphicle_root`, the stored
        // source paths), which a repository can ship, are checked as a scan
        // of `root` checks them (GHSA-g6c9-j4vm-mwq4).
        if crate::fsutil::output_leads_away(&out) {
            return Err(format!(
                "{} leads to another machine; it is not served",
                out.display()
            )
            .into());
        }
        let _scan = crate::fsutil::begin_scan(&root);
        // Stored source paths are relative to the directory the graph was built
        // from. `.graphicle_root` records the path it was given: absolute, or
        // relative to that directory. Confirm against the stored paths.
        let marker = crate::fsutil::read_local(&out.join(".graphicle_root"))
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .map(|s| PathBuf::from(s.trim_start_matches('\u{feff}').trim()));
        let graph = load_graph(&graph_path)?;
        let mut bases = vec![];
        if let Some(marker) = &marker {
            if marker.is_absolute() {
                bases.push(crate::extractors::resolution::resolved(marker));
            } else if root.ends_with(marker) {
                let mut base = root.clone();
                for _ in marker.components() {
                    base.pop();
                }
                bases.push(base);
            }
        }
        bases.push(root.clone());
        bases.push(crate::extractors::resolution::resolved(Path::new(".")));
        let sample = graph
            .nodes
            .iter()
            .filter_map(|n| n.attributes.get("source_file").and_then(Value::as_str))
            .filter(|s| !s.is_empty() && !Path::new(s).is_absolute())
            .take(25)
            .collect::<Vec<_>>();
        let project_root = bases
            .iter()
            .find(|base| {
                !sample.is_empty()
                    && sample
                        .iter()
                        .filter(|s| {
                            let path = base.join(s);
                            crate::fsutil::may_follow(&path) && path.exists()
                        })
                        .count()
                        * 2
                        > sample.len()
            })
            .cloned()
            .unwrap_or_else(|| root.clone());
        let ignore = IgnoreState::new(
            &root,
            &watch::build_excludes(&out),
            watch::build_gitignore(&out),
            &mut EncodingWarnings::default(),
        )?;
        let context = GraphContext::new(graph)?;
        Ok(Arc::new(Self {
            root,
            project_root,
            out,
            graph_path,
            current: RwLock::new(Arc::new(context)),
            pending: Mutex::new(Pending::default()),
            publish: Mutex::new(()),
            ignore: Mutex::new(ignore),
            stats: Mutex::new(LiveStats::default()),
            context_cache: Mutex::new(None),
            reuse_context: AtomicBool::new(
                !std::env::var("GRAPHICLE_LIVE_CONTEXT_CACHE").is_ok_and(|v| v == "0"),
            ),
        }))
    }
    pub fn graph_path(&self) -> &Path {
        &self.graph_path
    }
    pub fn context(&self) -> Arc<GraphContext> {
        self.current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub fn stats(&self) -> LiveStats {
        self.stats.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn fail(&self, error: impl ToString) {
        self.stats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_error = Some(error.to_string());
    }
    /// Paths an event batch can affect: inside the root, outside `.graphicle/`
    /// and hidden directories, not ignored, and watched by the `watch` command.
    fn relevant(&self, paths: BTreeSet<PathBuf>) -> BTreeSet<PathBuf> {
        let mut ignore = self.ignore.lock().unwrap_or_else(|e| e.into_inner());
        let mut warnings = EncodingWarnings::default();
        // Link checks are remembered within this batch only ([`watch::present`]).
        crate::fsutil::forget_link_checks();
        // The batch is looked at as a scan of the served folder: on a share
        // the user chose, its own files are checked even while a scan of
        // another folder runs in this process.
        let _scan = crate::fsutil::begin_scan(&self.root);
        paths
            .into_iter()
            .map(|p| crate::detect_ignore::absolute_lexical(&p))
            .filter(|p| {
                let Ok(rel) = p.strip_prefix(&self.root) else {
                    return false;
                };
                if p.starts_with(&self.out)
                    || rel.components().any(|c| {
                        let name = c.as_os_str().to_string_lossy();
                        name.starts_with('.') || name == crate::paths::OUT_DIR_NAME.as_str()
                    })
                {
                    return false;
                }
                // A path that is, or lies below, a link to another machine
                // counts as removed; the ignore rules, which read the ignore
                // files of its folders and test whether it is a folder, are
                // not asked about it (GHSA-g6c9-j4vm-mwq4).
                if !crate::fsutil::may_follow(p) {
                    return true;
                }
                // Nor is a file whose name, or that of the file a link leads
                // to, a scan keeps out.
                !ignore.predicate(p, &mut warnings).unwrap_or(false)
                    && (!watch::present(p)
                        || (watch::is_code(p)
                            && !crate::detect::is_sensitive(p)
                            && !crate::detect::leads_to_hidden_file(p, &mut ignore, &mut warnings)))
            })
            .collect()
    }
    /// Keep (the default) or rebuild the resolution context between updates.
    #[doc(hidden)]
    pub fn set_reuse_context(&self, on: bool) {
        self.reuse_context.store(on, Ordering::Relaxed);
        *self.context_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    /// Apply `changed` to the resident graph and publish the result.
    pub fn apply(&self, changed: &BTreeSet<PathBuf>) -> Result<bool> {
        let _publish = self.publish.lock().unwrap_or_else(|e| e.into_inner());
        let current = self.context();
        // The resolution context of the served graph, kept between updates
        // (rebuilt once after a background rebuild replaced the graph).
        let key = Arc::as_ptr(&current) as usize;
        let reuse = self.reuse_context.load(Ordering::Relaxed);
        let mut cached = self
            .context_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .filter(|(k, _)| reuse && *k == key)
            .map(|(_, c)| c)
            .unwrap_or_else(|| ContextCache::of(&current.graph));
        let Some((patched, touched)) = patch_with(
            &current.graph,
            &self.root,
            &self.project_root,
            changed,
            Some(&cached),
        )?
        else {
            *self.context_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, cached));
            return Ok(false);
        };
        let started = Instant::now();
        let index = if patched.merged {
            crate::serve_search::SearchIndex::new(&patched.graph)
        } else {
            current
                .index
                .patched(&patched.graph, &patched.remap, patched.first_new)
        };
        cached = cached.after(&patched.graph, &touched);
        // A record merged into a surviving node changed that node: start over.
        let keep_cache = !patched.merged;
        let next = Arc::new(GraphContext::with_index(patched.graph, index)?);
        if std::env::var("GRAPHICLE_WATCH_TIMING").is_ok_and(|v| v == "1") {
            eprintln!(
                "[live timing] context_index={:.1}ms",
                started.elapsed().as_secs_f64() * 1000.0
            );
        }
        *self.context_cache.lock().unwrap_or_else(|e| e.into_inner()) =
            keep_cache.then_some((Arc::as_ptr(&next) as usize, cached));
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = next;
        self.stats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fast_patches += 1;
        Ok(true)
    }
    /// Apply a batch in memory and queue it for the background rebuild, as
    /// the event loop does for every batch it sees.
    pub fn observe(&self, changed: &BTreeSet<PathBuf>) -> Result<bool> {
        let applied = self.apply(changed);
        self.note(changed);
        applied
    }
    /// Record a batch for the next background rebuild.
    fn note(&self, changed: &BTreeSet<PathBuf>) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.exact.extend(changed.iter().cloned());
        if pending.running {
            pending.since_start.extend(changed.iter().cloned());
        }
        pending.last_change = Some(Instant::now());
    }
    /// Run the incremental rebuild of `.graphicle/` for everything noted so
    /// far, then serve the rebuilt graph.json. Changes that arrived while it
    /// ran are re-applied on top and left for the next rebuild.
    pub fn settle(&self) -> Result<()> {
        match self.take_batch(false) {
            Some(batch) => self.settle_with(batch),
            None => Ok(()),
        }
    }
    /// The pending batch, marking a background rebuild as running. With `due`,
    /// only once changes have been quiet for `SETTLE`.
    fn take_batch(&self, due: bool) -> Option<BTreeSet<PathBuf>> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.running
            || pending.exact.is_empty()
            || due && pending.last_change.is_none_or(|t| t.elapsed() < SETTLE)
            || due && pending.retry_at.is_some_and(|t| Instant::now() < t)
        {
            return None;
        }
        pending.running = true;
        pending.since_start.clear();
        Some(std::mem::take(&mut pending.exact))
    }
    fn settle_with(&self, batch: BTreeSet<PathBuf>) -> Result<()> {
        self.settle_using(batch, |batch| self.rebuild_and_serve(batch))
    }
    /// Run `rebuild` over a batch [`Self::take_batch`] claimed, then release
    /// the claim: a failed rebuild, or one that panicked, puts the batch back
    /// for a later retry and is reported like any failure.
    fn settle_using(
        &self,
        batch: BTreeSet<PathBuf>,
        rebuild: impl FnOnce(&BTreeSet<PathBuf>) -> Result<()>,
    ) -> Result<()> {
        let result = caught("the rebuild", || rebuild(&batch));
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.running = false;
        if result.is_err() {
            pending.exact.extend(batch);
            pending.failures = pending.failures.saturating_add(1);
            pending.retry_at = Some(Instant::now() + retry_delay(pending.failures));
        } else {
            pending.failures = 0;
            pending.retry_at = None;
        }
        drop(pending);
        self.stats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .exact_rebuilds += 1;
        result
    }
    /// The incremental rebuild of `.graphicle/` for `batch`, then the rebuilt
    /// graph served with the changes made meanwhile applied on top.
    fn rebuild_and_serve(&self, batch: &BTreeSet<PathBuf>) -> Result<()> {
        watch::rebuild(
            &self.root,
            &watch::RebuildOptions {
                changed_paths: Some(batch.iter().cloned().collect()),
                ..Default::default()
            },
        )?;
        let _publish = self.publish.lock().unwrap_or_else(|e| e.into_inner());
        let later = std::mem::take(
            &mut self
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .since_start,
        );
        let mut graph = load_graph(&self.graph_path)?;
        if !later.is_empty()
            && let Some(patched) = patch(&graph, &self.root, &self.project_root, &later)?
        {
            graph = patched.graph;
        }
        *self.current.write().unwrap_or_else(|e| e.into_inner()) =
            Arc::new(GraphContext::new(graph)?);
        // The served graph is a new one: its context is rebuilt on demand.
        *self.context_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(())
    }
    /// Watch the repository with OS file events until `stop` is set.
    pub fn run(self: &Arc<Self>, stop: &'static AtomicBool) -> Result<()> {
        use notify::Watcher;
        let (tx, rx) = mpsc::channel::<PathBuf>();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if let Ok(event) = event
                    && !matches!(event.kind, notify::EventKind::Access(_))
                {
                    for path in event.paths {
                        let _ = tx.send(path);
                    }
                }
            })
            .map_err(|e| crate::Error::from(format!("cannot watch: {e}")))?;
        watcher
            .watch(&self.root, notify::RecursiveMode::Recursive)
            .map_err(|e| {
                crate::Error::from(format!("cannot watch {}: {e}", self.root.display()))
            })?;
        eprintln!("Live: watching {}", self.root.display());
        while !stop.load(Ordering::Relaxed) {
            let mut batch = BTreeSet::new();
            let mut first_seen = None;
            if let Ok(first) = rx.recv_timeout(Duration::from_millis(100)) {
                let started = Instant::now();
                first_seen = Some(started);
                batch.insert(first);
                const MAX_DEBOUNCE_WINDOW: Duration = Duration::from_millis(250);
                const MAX_DEBOUNCE_EVENTS: usize = 4096;
                while started.elapsed() < MAX_DEBOUNCE_WINDOW && batch.len() < MAX_DEBOUNCE_EVENTS {
                    let Ok(next) = rx.recv_timeout(DEBOUNCE) else {
                        break;
                    };
                    batch.insert(next);
                }
            }
            let batch = self.relevant(batch);
            if !batch.is_empty() {
                let started = Instant::now();
                match caught("the live update", || self.apply(&batch)) {
                    Ok(true) => eprintln!(
                        "Live update: {} file(s) in {:.0} ms (batched for {:.0} ms)",
                        batch.len(),
                        started.elapsed().as_secs_f64() * 1000.0,
                        first_seen.map_or(0.0, |t| (started - t).as_secs_f64() * 1000.0)
                    ),
                    Ok(false) => {}
                    Err(e) => {
                        eprintln!("Live update failed: {e}");
                        self.fail(e);
                    }
                }
                self.note(&batch);
            }
            if let Some(batch) = self.take_batch(true) {
                let live = self.clone();
                let batch_backup = batch.clone();
                // The rebuild extracts: the parse stack.
                let settled = crate::par::spawn_parse_thread("graphicle-live-rebuild", move || {
                    let started = Instant::now();
                    match live.settle_with(batch) {
                        Ok(()) => eprintln!(
                            "Live rebuild: .graphicle updated in {:.0} ms",
                            started.elapsed().as_secs_f64() * 1000.0
                        ),
                        Err(e) => {
                            eprintln!("Live rebuild failed: {e}");
                            live.fail(e);
                        }
                    }
                });
                if let Err(e) = settled {
                    {
                        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                        pending.running = false;
                        pending.exact.extend(batch_backup);
                        pending.failures = pending.failures.saturating_add(1);
                        pending.retry_at = Some(Instant::now() + retry_delay(pending.failures));
                    }
                    eprintln!("Live rebuild failed: {e}");
                    self.fail(e);
                }
            }
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// On Unix `//x` is the local path `/x`: a file reached that way exists,
    /// so a check that looked would find it.
    fn remote(path: &Path) -> PathBuf {
        PathBuf::from(format!("/{}", path.display()))
    }

    /// 0.1.21 review (r4): a background rebuild that keeps failing is
    /// retried after a growing wait, not at every 100 ms poll.
    #[test]
    fn a_failing_rebuild_is_retried_with_a_growing_wait() {
        assert_eq!(retry_delay(1), SETTLE);
        assert_eq!(retry_delay(2), SETTLE * 2);
        assert!((1..20).all(|n| retry_delay(n) <= retry_delay(n + 1)));
        assert_eq!(retry_delay(u32::MAX), RETRY_MAX);
    }

    fn graph_json(dir: &Path) -> PathBuf {
        let out = dir.join(".graphicle");
        std::fs::create_dir_all(&out).unwrap();
        let path = out.join("graph.json");
        std::fs::write(
            &path,
            r#"{"directed":false,"multigraph":false,"graph":{},"nodes":[{"id":"a","label":"a","source_file":"pkg/a.py"},{"id":"b","label":"b","source_file":"pkg/b.py"}],"links":[]}"#,
        )
        .unwrap();
        path
    }

    /// 0.1.21 (O11): the folder `.graphicle_root` names and the stored
    /// source paths are not looked at on another machine, and an output
    /// folder holding a link to another machine is not served.
    #[test]
    fn a_shipped_root_marker_on_another_machine_is_not_looked_at() {
        let dir = tempfile::tempdir().unwrap();
        let base = crate::fsutil::resolve_missing(dir.path()).unwrap();
        let (root, elsewhere) = (base.join("repo"), base.join("elsewhere"));
        for rel in ["pkg/a.py", "pkg/b.py"] {
            let file = elsewhere.join(rel);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
        std::fs::create_dir_all(&root).unwrap();
        let graph_path = graph_json(&root);
        std::fs::write(
            root.join(".graphicle/.graphicle_root"),
            remote(&elsewhere).to_string_lossy().as_bytes(),
        )
        .unwrap();
        let live = LiveGraph::new(&graph_path, &root).unwrap();
        assert_eq!(live.project_root, live.root);

        std::os::unix::fs::symlink(
            remote(&elsewhere.join("pkg")),
            root.join(".graphicle/cache"),
        )
        .unwrap();
        assert!(LiveGraph::new(&graph_path, &root).is_err());
    }

    /// A background rebuild that panics releases its batch: the batch is
    /// put back for a retry, the panic is reported as the failure, and the
    /// next rebuild can claim the batch.
    #[test]
    fn a_rebuild_that_panics_puts_its_batch_back() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::fsutil::resolve_missing(dir.path()).unwrap();
        let graph_path = graph_json(&root);
        let live = LiveGraph::new(&graph_path, &root).unwrap();
        let changed = BTreeSet::from([root.join("pkg/a.py")]);
        live.note(&changed);
        let batch = live.take_batch(false).unwrap();
        let result = live.settle_using(batch, |_| panic!("rebuild broke"));
        let error = format!("{:?}", result.unwrap_err());
        assert!(error.contains("rebuild broke"), "{error}");
        {
            let pending = live.pending.lock().unwrap();
            assert!(!pending.running);
            assert_eq!(pending.exact, changed);
            assert_eq!(pending.failures, 1);
        }
        assert_eq!(live.take_batch(false), Some(changed));
    }

    /// 0.1.21 (O11): a patch runs as a scan of the watched folder, so a
    /// changed path spelled on another machine is not extracted.
    #[test]
    fn a_patch_does_not_look_at_paths_on_another_machine() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::fsutil::resolve_missing(dir.path()).unwrap();
        let file = root.join("a.py");
        std::fs::write(&file, "def f():\n    return 1\n").unwrap();
        let g = Graph::new(false, false);
        let changed = BTreeSet::from([remote(&file)]);
        assert!(patch(&g, &root, &root, &changed).unwrap().is_none());
    }

    /// A source that is a link on this computer stays in the graph when it
    /// changes.
    #[test]
    fn a_changed_source_that_is_a_local_link_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::fsutil::resolve_missing(dir.path()).unwrap();
        std::fs::create_dir(root.join("real")).unwrap();
        std::fs::write(root.join("real/a.py"), "def f():\n    return 1\n").unwrap();
        let link = root.join("a.py");
        std::os::unix::fs::symlink(root.join("real/a.py"), &link).unwrap();
        let g = Graph::new(false, false);
        let patched = patch(&g, &root, &root, &BTreeSet::from([link]))
            .unwrap()
            .unwrap();
        let labels: Vec<_> = patched
            .graph
            .nodes
            .iter()
            .map(|n| &n.attributes["label"])
            .collect();
        assert!(labels.iter().any(|l| *l == "f()"), "{labels:?}");
    }

    /// 0.1.21 (O9): a changed path below a link to another machine counts
    /// as removed without the ignore rules reading that folder's ignore file.
    #[test]
    fn a_path_below_a_link_to_another_machine_is_not_tested_by_ignore_rules() {
        let dir = tempfile::tempdir().unwrap();
        let base = crate::fsutil::resolve_missing(dir.path()).unwrap();
        let root = base.join("repo");
        let real = base.join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("x.py"), "").unwrap();
        std::fs::write(real.join(".gitignore"), "x.py\n").unwrap();
        std::fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(remote(&real), root.join("sub")).unwrap();
        let graph_path = graph_json(&root);
        let live = LiveGraph::new(&graph_path, &root).unwrap();
        let path = root.join("sub/x.py");
        let relevant = live.relevant(BTreeSet::from([path.clone()]));
        assert!(relevant.contains(&path), "{relevant:?}");
    }
}
