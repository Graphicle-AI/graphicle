// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/__main__.py, graphify/cli.py
use crate::{
    Result, build,
    cli::{Args, Output, expand},
    cli_state::{ar, strings},
    git_run::{CheckedGit, GitUse},
    paths, serve_search as search,
    stored_paths::{self, RecordedRoot},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
/// `query` usage, printed for a lone `--help` (Graphify 0.9.97, #4830).
pub const QUERY_USAGE: &str = "query \"<question>\" [--dfs] [--no-doc-demotion] [--context C] [--seed X] [--no-tests] [--exclude REGEX] [--budget N] [--depth N] [--graph PATH]";
/// `section` usage (Graphify 0.9.110, 0391b037).
pub const SECTION_USAGE: &str =
    "section \"<heading>\" | \"path/file.md::<heading>\" [--max-chars N] [--graph PATH]";
/// `explain` usage, printed for a lone `--help` (Graphify 0.9.97).
pub const EXPLAIN_USAGE: &str = "explain \"<node>\" [--all] [--graph PATH]";
/// `retrieve <question> [--graph PATH] [--budget N] [--root DIR] [--include-tests] [--json [--explain]]`.
pub fn retrieve(a: &Args, out: &mut Output) -> Result<()> {
    let question = a.require(
        0,
        "retrieve <question> [--graph PATH] [--budget N] [--include-tests] [--json [--explain]]",
    )?;
    let gp = crate::cli_state::resolve(&a.graph());
    let (g, index) =
        crate::serve_socket::shared_indexed(&gp, None, None, crate::snapshot::Variant::Query)?;
    let budget = a.number("budget", 2000)?.clamp(100, 100_000) as usize;
    let options = crate::retrieve::Options {
        budget,
        snippet_lines: 20,
        root: a
            .get("root")
            .map(expand)
            .or_else(|| crate::retrieve::root_for(&gp)),
        include_tests: a.flag("include-tests"),
    };
    let (items, ranking) = crate::retrieve::retrieve_ranked(&g, &index, question, &options);
    if a.flag("json") {
        let mut value = crate::retrieve::render_json(question, &items, budget);
        if a.flag("explain") {
            value["ranking"] = crate::retrieve::ranking_json(&ranking, 200);
        }
        out.json(value.to_string());
    } else {
        out.line(crate::retrieve::render_text(question, &items, budget));
    }
    Ok(())
}
/// An empty `--graph` (or, for `affected`, `--relation`) value, and a
/// non-positive `affected --depth`, are refused before anything is read
/// (Graphify 0.9.131, #6048, #6049, #6050).
fn check_flag_values(command: &str, a: &Args) -> Result<()> {
    if a.get("graph") == Some("") {
        return Err("--graph requires a path".into());
    }
    if command == "affected" {
        if a.all("relation").iter().any(String::is_empty) {
            return Err("--relation requires a value".into());
        }
        if a.number("depth", 2)? < 1 {
            return Err("--depth must be >= 1".into());
        }
    }
    Ok(())
}
pub fn query(command: &str, a: &Args, out: &mut Output) -> Result<()> {
    if matches!(command, "affected" | "god-nodes" | "god_nodes") {
        check_flag_values(command, a)?;
    }
    let gp = crate::cli_state::resolve(&a.graph());
    let (g, index) = crate::serve_socket::shared_indexed(
        &gp,
        if command == "query" { None } else { Some(true) },
        (command == "path").then_some(true),
        match command {
            "query" => crate::snapshot::Variant::Query,
            "path" => crate::snapshot::Variant::Path,
            _ => crate::snapshot::Variant::Explain,
        },
    )?;
    index.share_traversal(&g);
    let q = a.positional(0).unwrap_or("");
    let answered = Instant::now();
    let result = query_loaded(command, a, out, &gp, g, &index, q);
    if crate::snapshot::timing() {
        eprintln!(
            "[graphicle timing] {command} {:.1} ms",
            answered.elapsed().as_secs_f64() * 1e3
        );
    }
    result
}
fn query_loaded(
    command: &str,
    a: &Args,
    out: &mut Output,
    gp: &Path,
    g: Arc<crate::graph::Graph>,
    index: &search::SearchIndex,
    q: &str,
) -> Result<()> {
    let gp = gp.to_path_buf();
    match command {
        "query" => {
            a.require(0, QUERY_USAGE)?;
            // `--no-tests` and `--exclude REGEX` drop nodes by source path
            // before traversal: they can neither seed nor connect results
            // (Graphify 0.9.123, fd287899).
            let mut exclusions = vec![];
            for pattern in a.all("exclude") {
                if pattern.is_empty() {
                    return Err("error: --exclude needs a source path regex".into());
                }
                exclusions.push(
                    fancy_regex::Regex::new(&pattern)
                        .map_err(|e| format!("error: invalid --exclude regex: {e}"))?,
                );
            }
            let no_tests = a.flag("no-tests");
            let filtered = if no_tests || !exclusions.is_empty() {
                let excluded: Vec<Value> = g
                    .nodes
                    .iter()
                    .filter(|n| {
                        let source = n
                            .attributes
                            .get("source_file")
                            .filter(|v| crate::build::truthy(v))
                            .map(crate::python_compat::string)
                            .unwrap_or_default()
                            .replace('\\', "/");
                        (no_tests && crate::paths::is_test_path(&source))
                            || exclusions
                                .iter()
                                .any(|rx| rx.is_match(&source).unwrap_or(false))
                    })
                    .map(|n| n.id.clone())
                    .collect();
                if excluded.is_empty() {
                    None
                } else {
                    let mut kept = (*g).clone();
                    kept.remove_nodes_from(&excluded)?;
                    let kept_index = search::SearchIndex::new(&kept);
                    Some((Arc::new(kept), kept_index))
                }
            } else {
                None
            };
            let (g, index) = match &filtered {
                Some((kept, kept_index)) => (kept.clone(), kept_index),
                None => (g.clone(), index),
            };
            let mode = if a.flag("dfs") { "dfs" } else { "bfs" };
            // `--depth` (1-6) and the project's `.graphiclerc` defaults
            // `query_budget`/`query_depth`; explicit options win (Graphify
            // 0.9.102).
            let depth = match a.get("depth") {
                None => None,
                Some(raw) => Some(
                    raw.trim()
                        .parse::<i64>()
                        .ok()
                        .filter(|d| (1..=6).contains(d))
                        .ok_or_else(|| "--depth must be an integer from 1 to 6".to_string())?,
                ),
            };
            let budget = a
                .get("budget")
                .map(|_| a.number("budget", 2000))
                .transpose()?;
            let graph_root = graph_root_for(&gp);
            let settings = match crate::rcfile::load_rc_file(&graph_root) {
                Ok(settings) => settings,
                Err(e) => {
                    out.warn(format!(
                        "warning: ignoring project settings in {}: {e}",
                        graph_root.join(crate::rcfile::RC_FILENAME).display()
                    ));
                    Default::default()
                }
            };
            let budget = budget.or(settings.query_budget).unwrap_or(2000);
            let depth = depth.or(settings.query_depth).unwrap_or(2);
            let seeds = a.all("seed");
            // `--no-doc-demotion` for a docs-first corpus, else the project's
            // `demote_docs` / `query_demote_docs` (Graphify 0.9.106, #5084;
            // 0.9.118).
            let demote_docs = if a.flag("no-doc-demotion") || a.flag("no-demote-docs") {
                false
            } else if a.flag("demote-docs") || a.flag("doc-demotion") {
                true
            } else {
                settings
                    .demote_docs
                    .or(settings.query_demote_docs)
                    .unwrap_or(true)
            };
            let start = Instant::now();
            let result = crate::serve_text::query_text(
                &g,
                index,
                q,
                crate::serve_text::QueryOptions {
                    mode,
                    depth,
                    budget,
                    filters: &a.all("context"),
                    path: gp.to_str(),
                    seeds: Some(&seeds),
                    // The root `affected` derives (#2706): <root>/.graphicle/graph.json.
                    seed_root: Some(&graph_root),
                    demote_docs,
                },
            )?;
            crate::querylog::log_query(
                &json!({"kind":"query","question":q,"corpus":gp,"result":result,"duration_ms":start.elapsed().as_secs_f64()*1000.0,"extra":{"mode":mode,"depth":depth,"token_budget":budget,"seeds":(!seeds.is_empty()).then_some(&seeds)}}),
            );
            crate::cli_guard::touch_query(&gp);
            out.line(&result);
            // An exact name of several nodes is refused as ambiguous (Graphify
            // 0.9.93, #4511); an unresolved --seed is a miss.
            if crate::serve_find::is_ambiguity_refusal(Some(&result)) {
                out.exit_code = crate::cli::EXIT_AMBIGUOUS;
            } else if result == crate::serve_text::QUERY_NO_MATCH
                || result.starts_with("No unique node match for --seed:")
            {
                out.exit_code = crate::cli::EXIT_NOT_FOUND;
            }
        }
        "path" => {
            a.direction()?;
            let target = a.require(1, "path <source> <target> [--graph PATH]")?;
            let answer = crate::serve_find::shortest_path_cli(
                &g,
                index,
                &json!({"source":q,"target":target,"undirected":a.flag("undirected"),"max_hops":i64::MAX}),
            )?;
            if let Some(refusal) = answer.refusal {
                out.warn(
                    answer
                        .text
                        .replacen("No node matching source ", "No node matching ", 1)
                        .replacen("No node matching target ", "No node matching ", 1),
                );
                out.exit_code = match refusal {
                    crate::serve_find::Refusal::Ambiguous => crate::cli::EXIT_AMBIGUOUS,
                    crate::serve_find::Refusal::NotFound => crate::cli::EXIT_NOT_FOUND,
                };
                return Ok(());
            }
            let result = answer
                .text
                .replace("Retry with undirected=true", "Re-run with --undirected");
            for line in result.lines() {
                if line.starts_with("warning:") {
                    out.warn(line);
                } else {
                    out.line(line);
                }
            }
            if let Some(hops) = answer.hops {
                crate::cli_guard::touch_query(&gp);
                crate::querylog::log_query(
                    &json!({"kind":"path","question":format!("{q} -> {target}"),"corpus":gp,"nodes_returned":hops}),
                );
            }
        }
        // The text of a Markdown section, read from its file (Graphify
        // 0.9.110, 0391b037).
        "section" => {
            a.require(0, SECTION_USAGE)?;
            let max_chars = match a.get("max-chars") {
                None => crate::sections::DEFAULT_MAX_CHARS,
                Some(raw) => match raw.trim().parse::<i64>() {
                    Ok(n) => n.max(1) as usize,
                    Err(_) => {
                        out.warn(format!("error: --max-chars needs an integer, got '{raw}'"));
                        out.exit_code = 1;
                        return Ok(());
                    }
                },
            };
            let i = match crate::sections::resolve_section_query(&g, index, q) {
                Ok(i) => i,
                Err(e) => {
                    out.line(&e);
                    out.exit_code = match crate::serve_find::Refusal::of(&e) {
                        crate::serve_find::Refusal::Ambiguous => crate::cli::EXIT_AMBIGUOUS,
                        crate::serve_find::Refusal::NotFound => crate::cli::EXIT_NOT_FOUND,
                    };
                    return Ok(());
                }
            };
            let node = crate::sections::node_value(&g, i);
            match crate::sections::read_section(
                &node,
                &crate::sections::section_root(&gp),
                max_chars,
            ) {
                Ok(section) => {
                    let label = search::label(&g, i);
                    out.line(crate::sections::format_section(&section, &label));
                    crate::querylog::log_query(
                        &json!({"kind":"section","question":q,"corpus":gp,"nodes_returned":1}),
                    );
                    crate::cli_guard::touch_query(&gp);
                }
                Err(reason) => {
                    out.warn(reason);
                    out.exit_code = 1;
                }
            }
        }
        "explain" => {
            a.require(0, EXPLAIN_USAGE)?;
            let show_all = a.flag("all");
            let i = match crate::serve_find::resolve(&g, index, q) {
                Ok(i) => i,
                Err(e) => {
                    out.line(&e);
                    out.exit_code = match crate::serve_find::Refusal::of(&e) {
                        crate::serve_find::Refusal::Ambiguous => crate::cli::EXIT_AMBIGUOUS,
                        crate::serve_find::Refusal::NotFound => crate::cli::EXIT_NOT_FOUND,
                    };
                    return Ok(());
                }
            };
            let get = |k| search::text(search::field(&g, i, k));
            // A node's `warning` (an unresolved Liquid metafield, Graphify
            // 0.9.122) shows between its type and its community.
            let warning = if crate::build::truthy(search::field(&g, i, "warning")) {
                format!("\n  warning: {}", get("warning"))
            } else {
                String::new()
            };
            out.line(format!(
                "Node: {}\n  ID:        {}\n{}\n  Type:      {}{warning}\n  Community: {}",
                search::label(&g, i),
                search::id(&g, i),
                format!(
                    "  Source:    {} {}",
                    get("source_file"),
                    get("source_location")
                )
                .trim_end(),
                get("file_type"),
                if get("community_name").is_empty() {
                    get("community")
                } else {
                    get("community_name")
                }
            ));
            if let Ok(overlay) = crate::reflect::load_learning_overlay(&gp) {
                let e = &overlay[search::id(&g, i)];
                if e.is_object() {
                    let status = crate::security::sanitize_label(&e["status"]);
                    let mut line = match status.as_str() {
                        "contested" => format!(
                            "  Lesson: contested (useful {} / dead-end {})",
                            e["uses"], e["neg"]
                        ),
                        "preferred" => format!(
                            "  Lesson: preferred source (start here) — {} useful, score={}",
                            e["uses"], e["score"]
                        ),
                        _ => format!(
                            "  Lesson: {} — {} useful, score={}",
                            if status.is_empty() {
                                "tentative"
                            } else {
                                &status
                            },
                            e["uses"],
                            e["score"]
                        ),
                    };
                    if e["stale"] == true {
                        line.push_str(" [code changed since — re-verify]");
                    }
                    out.line(line);
                }
            }
            let degrees = search::degrees(&g);
            out.line(format!("  Degree:    {}", degrees[i]));
            let mut connections = vec![];
            for incoming in [false, true] {
                for nb in search::neighbors(&g, i, incoming) {
                    let (u, v) = if incoming { (nb, i) } else { (i, nb) };
                    // One connection per parallel edge (Graphify 0.9.100).
                    for e in build::edge_datas(&g, &g.nodes[u].id, &g.nodes[v].id)? {
                        let e = e.clone();
                        let src = e.get("_src").unwrap_or(&g.nodes[u].id);
                        let forward = src == &g.nodes[i].id;
                        connections.push((forward, nb, e));
                    }
                }
            }
            if let Some(note) = crate::rust_unlinked::note(&g, i) {
                out.line(format!("\n{note}"));
            }
            if !connections.is_empty() {
                out.line(format!("\nConnections ({}):", connections.len()));
                connections.sort_by_key(|(_, nb, _)| std::cmp::Reverse(degrees[*nb]));
                let shown = if show_all {
                    connections.len()
                } else {
                    connections.len().min(20)
                };
                for (forward, nb, e) in &connections[..shown] {
                    let text = |k| e.get(k).map(search::text).unwrap_or_default();
                    // Every line of a folded edge (Graphify 0.9.122).
                    let lines = build::edge_lines(e);
                    let loc = if lines.len() > 1 {
                        lines
                            .iter()
                            .map(|n| format!("L{n}"))
                            .collect::<Vec<_>>()
                            .join(",")
                    } else {
                        text("source_location")
                    };
                    let at = if loc.is_empty() {
                        String::new()
                    } else {
                        format!(" {}:{loc}", text("source_file"))
                    };
                    out.line(format!(
                        "  {} {} [{}] [{}]{at}",
                        if *forward { "-->" } else { "<--" },
                        search::label(&g, *nb),
                        text("relation"),
                        // With its score (Graphify 0.9.99, #4882).
                        crate::serve_search::confidence_tag(e)
                    ));
                }
                if connections.len() > shown {
                    out.line(format!(
                        "  ... and {} more (--all lists all {})",
                        connections.len() - shown,
                        connections.len()
                    ));
                    let mut grouped = BTreeMap::new();
                    for (forward, _, e) in &connections[shown..] {
                        let sf = e
                            .get("source_file")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("(unknown file)");
                        *grouped
                            .entry((if *forward { "out" } else { "in" }, sf))
                            .or_insert(0usize) += 1;
                    }
                    let mut grouped = grouped.into_iter().collect::<Vec<_>>();
                    grouped.sort_by_key(|(k, n)| (std::cmp::Reverse(*n), *k));
                    out.line("  Grouped by file:");
                    for ((direction, sf), n) in grouped.iter().take(20) {
                        out.line(format!(
                            "    {} {sf}: {n} connection{}",
                            if *direction == "out" { "-->" } else { "<--" },
                            if *n == 1 { "" } else { "s" }
                        ));
                    }
                    if grouped.len() > 20 {
                        out.line(format!("    ... and {} more files", grouped.len() - 20));
                    }
                }
            }
            crate::querylog::log_query(
                &json!({"kind":"explain","question":q,"corpus":gp,"nodes_returned":connections.len()}),
            );
            crate::cli_guard::touch_query(&gp);
        }
        "affected" => {
            a.require(0, "affected <node> [--graph PATH]")?;
            let g = crate::serve_socket::shared_graph(&gp)?;
            let root = graph_root_for(&gp);
            let root = Some(root.as_path());
            // An unresolvable seed sets the documented exit code, as
            // `explain` does: 3 for an ambiguous name, 4 for no match
            // (Graphify 0.9.100, #4792).
            if crate::affected::resolve_seed(&g, q, root)?.is_none() {
                let trimmed = q.trim_end_matches(['/', '\\']);
                let normalized = if trimmed.is_empty() { q } else { trimmed };
                let index = crate::serve_search::SearchIndex::new(&g);
                let rivals = crate::serve_find::ambiguity(&g, &index, normalized);
                if rivals.is_empty() {
                    out.warn(format!("No unique node match for {q}"));
                    out.exit_code = crate::cli::EXIT_NOT_FOUND;
                } else {
                    out.warn(crate::serve_find::ambiguity_message(&g, q, &rivals));
                    out.exit_code = crate::cli::EXIT_AMBIGUOUS;
                }
                return Ok(());
            }
            let mut rels = a.all("relation");
            if rels.is_empty() {
                rels = crate::affected::DEFAULT_AFFECTED_RELATIONS
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
            }
            out.line(crate::affected::format_affected(
                &g,
                q,
                &rels,
                a.number("depth", 2)?,
                root,
            )?);
        }
        _ => {
            let top = a.number("top", 10)?;
            // Graphify 0.9.122 (cb2c2416): a negative --top is an error;
            // --top 0 lists nothing.
            if top < 0 {
                return Err("--top must be >= 0".into());
            }
            let g = crate::serve_socket::shared_graph(&gp)?;
            let gods = crate::analyze::god_nodes(
                &g,
                top,
                a.get("exclude-hubs")
                    .map(|_| a.float("exclude-hubs", 0.0))
                    .transpose()?,
            )?;
            if a.flag("json") {
                out.value(&json!(gods));
            } else {
                out.line("God nodes (most connected):");
                for (i, n) in gods.iter().enumerate() {
                    out.line(format!(
                        "  {}. {} - {} edges",
                        i + 1,
                        crate::security::sanitize_label(&n["label"]),
                        n["degree"]
                    ));
                }
            }
        }
    }
    Ok(())
}
/// `_graph_root_for` (Graphify 0.9.102): the project of a graph file, never
/// read through the working directory. An absolute `.graphicle_root` marker
/// beside it that names a folder wins (shared output); otherwise an exact,
/// relative output-folder suffix without `..` is stripped
/// (`<root>/.graphicle/graph.json`), else the file's own folder.
/// `_resolve_viz_show_hulls` (Graphify 0.9.127, 12de6569): `--no-hulls`
/// hides hyperedge hulls; otherwise the project's `viz_hulls` setting, else
/// None (the page decides by hyperedge count). Unreadable settings are
/// reported and ignored.
pub(crate) fn resolve_viz_show_hulls(
    graph: &Path,
    no_hulls: bool,
    out: &mut Output,
) -> Option<bool> {
    if no_hulls {
        return Some(false);
    }
    let root = graph_root_for(graph);
    match crate::rcfile::load_rc_file(&root) {
        Ok(settings) => settings.viz_hulls,
        Err(e) => {
            out.warn(format!(
                "warning: ignoring project settings in {}: {e}",
                root.join(crate::rcfile::RC_FILENAME).display()
            ));
            None
        }
    }
}
/// What the root marker `marker` says: a regular file, no link, of at most
/// 4096 bytes.
pub(crate) fn root_marker_text(marker: &Path) -> Option<String> {
    use std::io::Read;
    let file = crate::fsutil::open_no_follow(marker).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 4096 {
        return None;
    }
    let text = std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
        .ok()?
        .trim();
    (!text.is_empty()).then(|| text.to_owned())
}
pub(crate) fn read_confined_root_marker(marker: &Path, ceiling: &Path) -> Option<PathBuf> {
    if !crate::fsutil::may_follow(marker) {
        return None;
    }
    let text = root_marker_text(marker)?;
    if crate::fsutil::is_unc_like(Path::new(&text)) {
        return None;
    }
    let ceiling = if ceiling.as_os_str().is_empty() {
        Path::new(".")
    } else {
        ceiling
    };
    if crate::fsutil::is_unc_like(ceiling) {
        return None;
    }
    let ceiling = ceiling.canonicalize().ok()?;
    if crate::fsutil::is_unc_like(&ceiling) {
        return None;
    }
    let joined = ceiling.join(text);
    if !crate::fsutil::may_follow(&joined) {
        return None;
    }
    let candidate = joined.canonicalize().ok()?;
    if crate::fsutil::is_unc_like(&candidate) {
        return None;
    }
    (candidate.is_dir() && crate::fsutil::path_starts_with(&candidate, &ceiling))
        .then(|| crate::fsutil::plain(&candidate))
}

/// The project whose own output folder holds the graph `gp`:
/// `<project>/.graphicle/graph.json`, by the configured relative output path.
/// None when the graph lies in a folder the user chose elsewhere.
pub(crate) fn project_of_output(gp: &Path) -> Option<PathBuf> {
    let parent = gp
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let output = Path::new(paths::OUT_DIR.as_str());
    let parts: Vec<_> = output
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect();
    if parts.is_empty()
        || output.is_absolute()
        || parts
            .iter()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    let mine: Vec<_> = parent
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect();
    if mine.len() < parts.len() || mine[mine.len() - parts.len()..] != parts[..] {
        return None;
    }
    let mut root = parent;
    for _ in 0..parts.len() {
        root = root.parent().unwrap_or(Path::new(""));
    }
    Some(if root.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        root.to_path_buf()
    })
}

pub(crate) fn graph_root_for(gp: &Path) -> std::path::PathBuf {
    let parent = gp
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    // The marker can come with the repository: one that names another machine
    // than the output folder's is not looked at (GHSA-g6c9-j4vm-mwq4). What
    // prints source text asks `sections::section_root`, which is stricter.
    if let Some(root) = stored_paths::root_marker(parent) {
        return root;
    }
    let default_root = project_of_output(gp).unwrap_or_else(|| parent.to_path_buf());
    read_confined_root_marker(&parent.join(".graphicle_root"), &default_root)
        .unwrap_or(default_root)
}
pub fn install(command: &str, a: &Args, out: &mut Output) -> Result<()> {
    let generic = ["install", "uninstall"].contains(&command);
    for flag in &a.flags {
        if !["project", "strict", "purge", "help"].contains(&flag.as_str())
            || command == "install" && flag == "purge"
            || command == "uninstall" && flag == "strict"
        {
            return Err(crate::Error::invalid(format!(
                "unknown {command} option '--{flag}'"
            )));
        }
    }
    if let Some(option) = a.values.keys().find(|key| key.as_str() != "platform") {
        return Err(crate::Error::invalid(format!(
            "unknown {command} option '--{option}'"
        )));
    }
    if generic {
        let selections: std::collections::BTreeSet<_> = a
            .all("platform")
            .into_iter()
            .chain(a.pos.iter().cloned())
            .collect();
        if selections.len() > 1 {
            return Err(crate::Error::invalid("specify install platform only once"));
        }
    } else if command == "pi" && a.positional(0) == Some("guard") {
        // `pi guard install|uninstall|path` (Graphify 0.9.89).
        let verb = a.positional(1).filter(|_| a.pos.len() == 2);
        let Some(verb) = verb.filter(|v| ["install", "uninstall", "path"].contains(v)) else {
            out.warn(format!(
                "Usage: {0} pi [install|uninstall] | {0} pi guard [install|uninstall|path]",
                crate::cli::program()
            ));
            out.exit_code = 1;
            return Ok(());
        };
        let (lines, errors, code) = crate::install::pi_guard(verb)?;
        for line in lines {
            out.line(line);
        }
        for line in errors {
            out.warn(line);
        }
        out.exit_code = code;
        return Ok(());
    } else if a.pos.len() > 1 || a.get("platform").is_some() {
        return Err(crate::Error::invalid(
            "Unexpected platform or positional argument",
        ));
    }
    let mut o = crate::install::Options {
        project: a.flag("project"),
        strict: a.flag("strict"),
        ..Default::default()
    };
    let action = if generic {
        command
    } else {
        a.require(0, "<platform> install|uninstall [--project]")?
    };
    if !["install", "uninstall"].contains(&action) {
        return Err("Expected install or uninstall".into());
    }
    let selected = if generic {
        a.get("platform").or(a.positional(0))
    } else {
        Some(command)
    };
    let messages = if action == "uninstall" {
        if let Some(name) = selected {
            crate::install::uninstall(name, &o)?
        } else {
            crate::install::uninstall_all(&o, a.flag("purge"))?
        }
    } else {
        let name = selected.unwrap_or(if cfg!(windows) { "windows" } else { "claude" });
        if !generic
            && !o.project
            && [
                "claude", "aider", "codex", "opencode", "claw", "droid", "trae", "trae-cn",
                "hermes",
            ]
            .contains(&name)
        {
            crate::install::configure(name, &o, false)?
        } else {
            if name == "codebuddy" && !generic {
                o.project = false;
            }
            let mut m = crate::install::install(name, &o)?;
            if !generic && ["codebuddy", "kilo"].contains(&name) {
                m.extend(crate::install::configure(name, &o, false)?);
            }
            m
        }
    };
    for m in messages {
        out.line(m);
    }
    Ok(())
}
pub fn hook(a: &Args, out: &mut Output) -> Result<()> {
    let event = a.positional(1).unwrap_or("post-commit");
    match a.positional(0).unwrap_or("") {
        "install" => out.line(crate::hooks::install(Path::new("."))?),
        "uninstall" => out.line(crate::hooks::uninstall(Path::new("."))?),
        "status" => out.line(crate::hooks::status(Path::new("."))?),
        "launch" => {
            let s = crate::hooks::launch(Path::new("."), event)?;
            if !s.is_empty() {
                out.line(s);
            }
        }
        "run" => {
            let r = crate::hooks::run_worker(event)?;
            for s in r.messages {
                out.line(s);
            }
            if !r.success {
                out.exit_code = 1;
            }
        }
        _ => {
            return Err(format!(
                "Usage: {} hook install|uninstall|status",
                crate::cli::program()
            )
            .into());
        }
    }
    Ok(())
}
pub fn update(a: &Args, out: &mut Output) -> Result<()> {
    if a.pos.len() > 1 {
        return Err("update accepts at most one path argument".into());
    }
    for key in a.flags.iter().chain(a.values.keys()) {
        if ![
            "force",
            "history",
            "no-cluster",
            "follow-symlinks",
            "precise",
        ]
        .contains(&key.as_str())
        {
            return Err(format!("unknown update option: --{key}").into());
        }
    }
    // A folder the user names, or the one the last build recorded, which a
    // repository can ship: that one is not looked at on another machine.
    let (path, found) = match a.positional(0).map(expand) {
        Some(path) => {
            let found = path.exists();
            (path, found)
        }
        None => {
            let out = Path::new(paths::OUT_DIR.as_str());
            let path = match stored_paths::recorded_root(out) {
                RecordedRoot::Folder(root) => root,
                RecordedRoot::Missing => ".".into(),
                RecordedRoot::Elsewhere(root) => {
                    return Err(format!(
                        "the folder recorded in {} is on another machine ({root}); \
                         name the folder to update: {} update <path>",
                        out.join(".graphicle_root").display(),
                        crate::cli::program()
                    )
                    .into());
                }
            };
            let found = stored_paths::Home::of(out).exists(&path);
            (path, found)
        }
    };
    if !found {
        return Err(format!("path not found: {}", path.display()).into());
    }
    out.line(format!(
        "Updating code graph in {} (no LLM needed)...",
        path.display()
    ));
    // Graphify 0.9.102 (#4740): re-extract only the files whose content
    // differs from the manifest, once the early stop has found something
    // changed; `--force` and a manifest the baseline cannot vouch for keep
    // the full rebuild (see `watch::RebuildOptions::incremental`).
    let r = crate::watch::rebuild(
        &path,
        &crate::watch::RebuildOptions {
            incremental: true,
            force: crate::cli::force(a),
            no_cluster: a.flag("no-cluster"),
            follow_symlinks: a.flag("follow-symlinks"),
            block_on_lock: true,
            ..Default::default()
        },
    )?;
    for m in r.messages {
        out.line(m);
    }
    if !r.success {
        return Err("Nothing to update or rebuild failed — check output above.".into());
    }
    if a.flag("history") {
        crate::cli_history::fold_update(&path, out);
    }
    out.line(format!(
        "Code graph updated. For doc/paper/image changes run {} extract.",
        crate::cli::program()
    ));
    Ok(())
}
static STOP: AtomicBool = AtomicBool::new(false);
/// Windows console control handler: Ctrl+C and Ctrl+Break stop `watch` and
/// `serve` as SIGINT and SIGTERM do on Unix; other events keep the default.
#[cfg(windows)]
extern "system" fn console_stop(event: u32) -> i32 {
    const CTRL_C_EVENT: u32 = 0;
    const CTRL_BREAK_EVENT: u32 = 1;
    if matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
        STOP.store(true, Ordering::Relaxed);
        1
    } else {
        0
    }
}
fn stop_signals() {
    STOP.store(false, Ordering::Relaxed);
    #[cfg(windows)]
    {
        static INSTALLED: std::sync::Once = std::sync::Once::new();
        INSTALLED.call_once(|| {
            let _ = crate::win::add_ctrl_handler(console_stop);
        });
    }
    #[cfg(unix)]
    {
        extern "C" fn stop(_: i32) {
            STOP.store(true, Ordering::Relaxed);
        }
        unsafe {
            nix::libc::signal(
                nix::libc::SIGINT,
                stop as *const () as nix::libc::sighandler_t,
            );
            nix::libc::signal(
                nix::libc::SIGTERM,
                stop as *const () as nix::libc::sighandler_t,
            );
        }
    }
}
pub fn watch(a: &Args, _out: &mut Output) -> Result<()> {
    let p = expand(a.positional(0).unwrap_or("."));
    if !p.exists() {
        return Err(format!("path not found: {}", p.display()).into());
    }
    if a.flag("notify-only") {
        crate::watch::notify_only(&p)?;
        return Ok(());
    }
    stop_signals();
    crate::watch::watch(&p, a.positive_float("debounce", 2.0)?, &STOP, |s| {
        eprintln!("{s}")
    })
}
/// The warning for a server that other computers can reach without a key.
fn open_server_warning(listener: &std::net::TcpListener, key: Option<&str>) -> Option<String> {
    let reachable = !listener.local_addr().is_ok_and(|at| at.ip().is_loopback());
    (reachable && key.is_none_or(|key| key.trim().is_empty())).then(|| {
        "warning: this server listens beyond this computer without a key: anyone who reaches \
         it can read the graph. Set --api-key or GRAPHICLE_MCP_API_KEY."
            .to_string()
    })
}
pub fn serve(a: &Args, _out: &mut Output) -> Result<()> {
    // Opt-in: answer the CLI's read-only graph commands over a Unix socket
    // (see `serve_socket`) instead of serving MCP.
    if let Some(socket) = a.get("socket") {
        return crate::serve_socket::serve(&expand(socket));
    }
    let p = a.positional(0).map(expand).unwrap_or_else(|| a.graph());
    let transport = a.value("transport", "stdio");
    // Opt-in: keep the graph resident and apply file changes in memory, with
    // the normal incremental rebuild of .graphicle/ running in the background.
    let live = if a.flag("watch") {
        let graph = crate::extractors::resolution::resolved(&p);
        let root = a.get("root").map(expand).unwrap_or_else(|| {
            graph
                .parent()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."))
        });
        let live = crate::serve_live::LiveGraph::new(&graph, &root)?;
        // Over stdio, SIGINT/SIGTERM keep their default action (exit); the HTTP
        // transport installs its own stop handler below, which also ends this.
        let watcher = live.clone();
        // It extracts the changed files: the parse stack.
        crate::par::spawn_parse_thread("graphicle-live-watch", move || {
            if let Err(e) = watcher.run(&STOP) {
                eprintln!("serve --watch stopped: {e}");
            }
        })
        .map_err(crate::Error::from)?;
        Some(live)
    } else {
        None
    };
    let server = |p: &Path| match &live {
        Some(live) => crate::serve::Server::with_live(live.clone()),
        None => crate::serve::Server::new(p),
    };
    if transport == "stdio" {
        return crate::serve::serve_stdio(&server(&p));
    }
    if !["http", "streamable-http"].contains(&transport) {
        return Err("--transport must be stdio or http".into());
    }
    let port = a.number("port", 8080)?;
    if !(0..=65535).contains(&port) {
        return Err("--port must be between 0 and 65535".into());
    }
    let options = crate::serve_http::HttpOptions {
        host: a.value("host", "127.0.0.1").into(),
        port: port as u16,
        api_key: a
            .get("api-key")
            .map(str::to_string)
            .or_else(|| std::env::var("GRAPHICLE_MCP_API_KEY").ok()),
        path: a.value("path", "/mcp").into(),
        json_response: a.flag("json-response"),
        stateless: a.flag("stateless"),
        session_timeout: Some(a.float("session-timeout", 3600.0)?),
    };
    let listener = std::net::TcpListener::bind((options.host.as_str(), options.port))
        .map_err(crate::Error::from)?;
    let mut options = options;
    options.port = listener.local_addr().map_err(crate::Error::from)?.port();
    // An IPv6 bind host is bracketed in the printed URL (Graphify 0.9.120).
    let display_host = if options.host.contains(':') {
        format!("[{}]", options.host.trim_matches(['[', ']']))
    } else {
        options.host.clone()
    };
    eprintln!(
        "Graphicle MCP listening on http://{}:{}{}",
        display_host, options.port, options.path
    );
    if let Some(warning) = open_server_warning(&listener, options.api_key.as_deref()) {
        eprintln!("{warning}");
    }
    let server = Arc::new(crate::serve_http::HttpServer::new(
        Arc::new(server(&p)),
        options,
    )?);
    stop_signals();
    crate::serve_http::run(listener, server, &STOP)
}
pub fn prs(args: &[String], out: &mut Output) -> Result<()> {
    let mut d = build::Diagnostics::default();
    let runtime = crate::llm::Runtime::from_environment(&mut d);
    let triage = crate::prs::NativeTriage {
        runtime,
        commands: Arc::new(crate::prs::NativeCommands::default()),
    };
    let r = crate::prs::cmd_prs(
        args,
        &crate::prs::NativeCommands::default(),
        &triage,
        &crate::prs::RenderContext::default(),
    )?;
    out.stdout.push_str(&r.stdout);
    out.stderr.push_str(&r.stderr);
    out.exit_code = r.code;
    out.diagnostics(d);
    Ok(())
}
pub fn provider(a: &Args, out: &mut Output) -> Result<()> {
    let p = crate::install::Options::default()
        .home
        .join(".graphicle-graph/providers.json");
    let mut cfg = crate::install_fs::json_like(&p);
    let sub = a.positional(0).unwrap_or("");
    match sub {
        "list" => {
            if cfg.as_object().unwrap().is_empty() {
                out.line("No custom providers registered.");
            } else {
                for (k, v) in cfg.as_object().unwrap() {
                    out.line(format!("  {k}  ({})", v["base_url"].as_str().unwrap_or("")));
                }
            }
        }
        "show" => {
            let name = a.require(1, "provider show <name>")?;
            let v = cfg
                .get(name)
                .ok_or_else(|| format!("Provider '{name}' not found."))?;
            out.value(&json!({name:v}));
        }
        "add" => {
            let name = a.require(
                1,
                "provider add <name> --base-url URL --default-model MODEL --env-key KEY",
            )?;
            let mut d = build::Diagnostics::default();
            let builtins = crate::llm_config::Configuration::builtins(Default::default());
            if builtins.backends.contains_key(name) {
                return Err(
                    format!("'{name}' is a built-in provider and cannot be overridden.").into(),
                );
            }
            let url = a.get("base-url").ok_or("--base-url is required")?;
            let model = a
                .get("default-model")
                .ok_or("--default-model is required")?;
            let key = a.get("env-key").ok_or("--env-key is required")?;
            if !crate::llm_config::provider_base_url_ok(url, name, false, &mut d) {
                return Err("refusing to add provider with unsafe base_url".into());
            }
            // A price must be a finite, non-negative number: a NaN, infinite
            // or negative one poisons every cost estimate (Graphify 0.9.104,
            // #5031).
            let price = |k: &str| -> Result<f64> {
                match a.get(k) {
                    None => Ok(0.0),
                    Some(text) => text
                        .trim()
                        .parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite() && *n >= 0.0)
                        .ok_or_else(|| {
                            format!("invalid price for --{k}: '{text}' (expected a finite, non-negative number)")
                                .into()
                        }),
                }
            };
            let (input, output) = (price("pricing-input")?, price("pricing-output")?);
            cfg[name] = json!({"base_url":url,"default_model":model,"env_key":key,"pricing":{"input":input,"output":output},"temperature":0});
            crate::install_fs::write(&p, &format!("{}\n", crate::install_fs::json_text(&cfg)))?;
            out.line(format!(
                "Provider '{name}' added. Use with: {} extract . --backend {name}",
                crate::cli::program()
            ));
        }
        "remove" => {
            let name = a.require(1, "provider remove <name>")?;
            if cfg.as_object_mut().unwrap().shift_remove(name).is_none() {
                return Err(format!("Provider '{name}' not found.").into());
            }
            crate::install_fs::write(&p, &format!("{}\n", crate::install_fs::json_text(&cfg)))?;
            out.line(format!("Provider '{name}' removed."));
        }
        _ => {
            return Err(format!(
                "Usage: {} provider list|show|add|remove",
                crate::cli::program()
            )
            .into());
        }
    }
    Ok(())
}
pub fn global(a: &Args, out: &mut Output) -> Result<()> {
    let mut store = crate::global_graph::GlobalStore::default_location()?;
    match a.positional(0).unwrap_or("") {
        "add" => {
            let p = expand(a.require(1, "global add <graph.json> [--as TAG]")?);
            let tags = build::distinct_repo_tags(&[crate::cli_state::resolve(&p)
                .to_string_lossy()
                .into_owned()]);
            let tag = a.get("as").unwrap_or(&tags[0]);
            let result = store.add(&p, tag)?;
            for warning in &store.warnings {
                out.warn(warning);
            }
            if result["skipped"] == true {
                out.line(format!(
                    "'{tag}' unchanged since last add - global graph not modified."
                ));
            } else {
                out.line(format!(
                    "Added '{tag}' to global graph: +{} nodes, -{} pruned. Global: {}",
                    result["nodes_added"],
                    result["nodes_removed"],
                    store.graph_path.display()
                ));
                if result["cross_repo_calls"].as_u64().unwrap_or(0) > 0 {
                    out.line(format!(
                        "  resolved {} member call(s) across repos",
                        result["cross_repo_calls"]
                    ));
                }
            }
        }
        "remove" => {
            let tag = a.require(1, "global remove <tag>")?;
            let removed = store.remove(tag)?;
            for warning in &store.warnings {
                out.warn(warning);
            }
            out.line(format!(
                "Removed '{tag}' from global graph ({removed} nodes pruned).",
            ));
        }
        "list" => {
            let repos = store.list()?;
            for warning in &store.warnings {
                out.warn(warning);
            }
            if repos.as_object().is_none_or(|r| r.is_empty()) {
                out.line(format!(
                    "Global graph is empty. Use '{} global add' to add a project.",
                    crate::cli::program()
                ));
            } else {
                out.line(format!("Global graph: {}", store.graph_path.display()));
                for (tag, info) in repos.as_object().unwrap() {
                    let count = info
                        .get("node_count")
                        .map(search::text)
                        .unwrap_or("?".into());
                    let added = info["added_at"]
                        .as_str()
                        .unwrap_or("?")
                        .chars()
                        .take(10)
                        .collect::<String>();
                    out.line(format!("  {tag}: {count} nodes, added {added}"));
                }
            }
        }
        "path" => out.line(store.graph_path.display().to_string()),
        _ => {
            return Err(format!(
                "Usage: {} global add|remove|list|path",
                crate::cli::program()
            )
            .into());
        }
    }
    Ok(())
}
/// An error when a folder to write in, one of a fixed name in the working
/// folder that a repository can ship as a link, leads to another machine.
fn refuse_leading_away(folder: &Path) -> Result<()> {
    if crate::fsutil::chosen_folder_leads_away(folder) {
        return Err(format!(
            "{} leads to another machine through a symbolic link; nothing is written there",
            folder.display()
        )
        .into());
    }
    Ok(())
}
pub fn misc(command: &str, a: &Args, out: &mut Output) -> Result<()> {
    match command {
        "save-result" => {
            let q = a.get("question").ok_or("--question is required")?;
            let answer = if let Some(p) = a.get("answer-file") {
                fs::read_to_string(expand(p))
                    .map_err(crate::Error::from)?
                    .trim()
                    .to_string()
            } else {
                a.get("answer")
                    .ok_or("--answer or --answer-file is required")?
                    .into()
            };
            let options = crate::ingest::SaveOptions {
                query_type: a.value("type", "query").into(),
                source_nodes: a.all("nodes"),
                outcome: a.get("outcome").map(str::to_string),
                correction: a.get("correction").map(str::to_string),
            };
            let memory = a.path(
                "memory-dir",
                Path::new(paths::OUT_DIR.as_str()).join("memory"),
            );
            refuse_leading_away(&memory)?;
            let p = crate::ingest::save_query_result(q, &answer, &memory, &options)?;
            out.line(format!("Saved to {}", p.display()));
        }
        "reflect" => {
            let memory = a.path(
                "memory-dir",
                Path::new(paths::OUT_DIR.as_str()).join("memory"),
            );
            let output = match a.get("out") {
                Some(path) => expand(path),
                None => {
                    // Not over a file of that name behind a link in the
                    // output folder.
                    let out = Path::new(paths::OUT_DIR.as_str());
                    stored_paths::check_output_folder(out)?;
                    crate::fsutil::own_output_folder(out, &out.join("reflections"))
                        .map_err(crate::Error::from)?;
                    out.join("reflections/LESSONS.md")
                }
            };
            let graph = a.graph();
            let graph = stored_paths::present(&graph).then_some(graph);
            let analysis = a.get("analysis").map(expand).or_else(|| {
                graph
                    .as_ref()
                    .and_then(|p| p.parent())
                    .map(|p| p.join(".graphicle_analysis.json"))
            });
            let labels = a.get("labels").map(expand).or_else(|| {
                graph
                    .as_ref()
                    .and_then(|p| p.parent())
                    .map(|p| p.join(".graphicle_labels.json"))
            });
            if a.flag("if-stale")
                && crate::reflect::lessons_fresh(
                    &output,
                    &memory,
                    graph.as_deref(),
                    analysis.as_deref(),
                    labels.as_deref(),
                )
            {
                out.line(format!(
                    "Lessons already up to date -> {} (skipped; omit --if-stale to force)",
                    output.display()
                ));
            } else {
                let (_, agg) = crate::reflect::reflect(
                    &memory,
                    &output,
                    crate::reflect::ReflectOptions {
                        graph: graph.as_deref(),
                        analysis: analysis.as_deref(),
                        labels: labels.as_deref(),
                        now: &crate::python_datetime::DateTime::now(),
                        half_life: a.float("half-life-days", 30.0)?,
                        min_corroboration: a.number("min-corroboration", 2)?,
                    },
                )?;
                out.line(format!(
                    "Reflected {} memories ({} useful, {} dead ends, {} corrected) -> {}",
                    agg["total"],
                    agg["counts"]["useful"],
                    agg["counts"]["dead_end"],
                    agg["counts"]["corrected"],
                    output.display()
                ));
            }
        }
        "add" => {
            let mut d = build::Diagnostics::default();
            let folder = a.path("dir", "raw");
            refuse_leading_away(&folder)?;
            let path = crate::ingest::Runtime::default().ingest(
                a.require(0, "add <url>")?,
                &folder,
                &crate::ingest::CaptureOptions {
                    author: a.get("author").map(str::to_string),
                    contributor: a.get("contributor").map(str::to_string),
                },
                &mut d,
            )?;
            out.diagnostics(d);
            out.line(format!("Saved to {}", path.display()));
            out.line(format!(
                "Run {} extract to update the graph.",
                crate::cli::program()
            ));
        }
        "tree" => {
            let gp = a.graph();
            let target = a.path(
                "output",
                gp.parent()
                    .unwrap_or(Path::new("."))
                    .join("GRAPH_TREE.html"),
            );
            let result = crate::tree_html::write_tree_html(
                &gp,
                &target,
                a.get("root"),
                a.number("max-children", 200)?,
                a.get("label"),
            )?;
            out.line(format!(
                "wrote {result} ({:.1} KB)",
                target.metadata().map_err(crate::Error::from)?.len() as f64 / 1024.0
            ));
        }
        "benchmark" => {
            let graph = a.positional(0).map(expand).unwrap_or_else(|| a.graph());
            let detected = Path::new(".graphicle_detect.json");
            let words = stored_paths::present(detected)
                .then(|| crate::install_fs::json_like(detected)["total_words"].as_i64())
                .flatten();
            let value = crate::benchmark::run_benchmark(Some(&graph), words, None, None)?;
            out.line(crate::benchmark::format_benchmark(&value, "utf-8"));
        }
        "diagnose" => {
            if a.positional(0) != Some("multigraph") {
                return Err(format!(
                    "Usage: {} diagnose multigraph [--graph PATH]",
                    crate::cli::program()
                )
                .into());
            }
            let mut d = build::Diagnostics::default();
            let summary = crate::diagnostics::diagnose_file(
                &a.graph(),
                a.direction()?,
                &crate::diagnostics::Options {
                    directed: true,
                    root: Some(crate::cli_state::resolve(Path::new("."))),
                    max_examples: a.number("max-examples", 5)?,
                    extract_path: a.get("extract-path").map(expand),
                },
                None,
                &mut d,
            )?;
            if a.flag("json") {
                out.value(&crate::diagnostics_report::format_json(&summary));
            } else {
                out.line(crate::diagnostics_report::format_report(&summary)?);
            }
            out.diagnostics(d);
        }
        "cache-check" => {
            let list = expand(a.require(0, "cache-check <files_from> [--root DIR]")?);
            let root = a.path("root", ".");
            let files = fs::read_to_string(&list)
                .map_err(crate::Error::from)?
                .lines()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>();
            let mut cache = crate::cache::ExtractionCache::default();
            let result = cache.check_semantic(
                &files,
                &crate::cache::SemanticOptions {
                    root: root.clone(),
                    mode: a
                        .get("mode")
                        .map(str::to_string)
                        .or_else(|| a.flag("deep").then(|| "deep".into())),
                    prompt_file: a.get("prompt-file").map(expand),
                    ..Default::default()
                },
            )?;
            let dir = root.join(paths::OUT_DIR.as_str());
            stored_paths::check_output_folder(&dir)?;
            fs::create_dir_all(&dir).map_err(crate::Error::from)?;
            if (0..3).any(|i| !ar(&result[i]).is_empty()) {
                paths::write_output_json(
                    &dir.join(".graphicle_cached.json"),
                    &json!({"nodes":result[0],"edges":result[1],"hyperedges":result[2]}),
                    None,
                    false,
                )
                .map_err(crate::Error::from)?;
            }
            paths::write_output_text(
                &dir.join(".graphicle_uncached.txt"),
                &strings(&result[3]).join("\n"),
            )
            .map_err(crate::Error::from)?;
            out.line(format!(
                "Cache: {} hit, {} miss",
                files.len() - ar(&result[3]).len(),
                ar(&result[3]).len()
            ));
            cache.flush();
        }
        "check-update" => {
            let p = expand(a.require(0, "check-update <path>")?);
            let mut messages = vec![];
            crate::watch::check_update(&p, &mut messages);
            for message in messages {
                out.line(message);
            }
        }
        "clone" => {
            let dest = clone_repo(
                a.require(0, "clone <github-url>")?,
                a.get("branch"),
                a.get("out").map(expand),
                out,
            )?;
            out.line(dest.display().to_string());
        }
        _ => return Err(format!("Unknown command: {command}").into()),
    }
    Ok(())
}
fn clone_repo(
    url: &str,
    branch: Option<&str>,
    output: Option<PathBuf>,
    out: &mut Output,
) -> Result<PathBuf> {
    let (git_url, owner, repo) = github_clone_target(url).ok_or("not a recognised GitHub URL")?;
    if branch.is_some_and(|s| s.starts_with('-')) {
        return Err("invalid branch name".into());
    }
    if [&owner, &repo]
        .iter()
        .any(|s| *s == "." || *s == ".." || s.contains(['\\', '\0']))
    {
        return Err("invalid repository name".into());
    }
    let dest = match output {
        Some(dest) => dest,
        None => {
            let repos_root = crate::install::Options::default()
                .home
                .join(".graphicle-graph/repos");
            let dest = repos_root.join(&owner).join(&repo);
            // The destination stays below the cache folder (Graphify
            // 0.9.131, #6047).
            if !dest.starts_with(&repos_root)
                || dest.strip_prefix(&repos_root).is_ok_and(|rel| {
                    rel.components()
                        .any(|c| !matches!(c, std::path::Component::Normal(_)))
                })
            {
                return Err(format!("invalid clone destination: {}", dest.display()).into());
            }
            dest
        }
    };
    if crate::fsutil::is_link(&dest) || crate::fsutil::link_points_remote(&dest) {
        return Err(format!("refusing symlink clone destination: {}", dest.display()).into());
    }
    let exists = dest.exists();
    let mut cmd;
    if exists {
        // The folder may hold any repository: one whose own configuration
        // names programs for a fetch or a merge is left as it is.
        let git = match CheckedGit::open(&dest, GitUse::Update) {
            Ok(git) => git,
            Err(reason) => {
                out.warn(format!("git pull skipped: {reason}"));
                out.line(format!("Ready at: {}", dest.display()));
                return Ok(dest);
            }
        };
        cmd = git.command(std::process::Command::new("git"));
        cmd.args([
            "-c",
            "core.symlinks=false",
            "-c",
            "filter.lfs.smudge=",
            "pull",
            "--no-recurse-submodules",
        ]);
        if let Some(branch) = branch {
            cmd.args(["origin", "--", branch]);
        }
    } else {
        if let Some(p) = dest.parent() {
            fs::create_dir_all(p).map_err(crate::Error::from)?;
        }
        cmd = crate::git_run::for_a_clone();
        cmd.args([
            "-c",
            "protocol.file.allow=never",
            "-c",
            "core.symlinks=false",
            "-c",
            "filter.lfs.smudge=",
            "clone",
            "--depth",
            "1",
        ]);
        if let Some(branch) = branch {
            cmd.args(["--branch", branch]);
        }
        cmd.arg("--").arg(git_url).arg(&dest);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    let r =
        crate::process::capture(&mut cmd, Duration::from_secs(600)).map_err(crate::Error::from)?;
    if !r.success {
        let e = crate::security::redact_secrets(&String::from_utf8_lossy(&r.stderr));
        let e = crate::security::redact_url(&e);
        if !exists {
            return Err(format!("git clone failed:\n{e}").into());
        }
        out.warn(format!("git pull failed:\n{e}"));
    }
    out.line(format!("Ready at: {}", dest.display()));
    Ok(dest)
}

/// `_clone_repo`'s URL check (Graphify 0.9.131, #6047): an anchored GitHub
/// HTTP(S), SSH or SCP-form URL with safe owner and repository parts, as
/// `(git URL, owner, repository)`. Anything else (another host, a `file:`
/// or `ext::` remote, `.` or `..` as the repository) is refused; the
/// refusal does not echo the URL, which may hold a token.
pub(crate) fn github_clone_target(url: &str) -> Option<(String, String, String)> {
    static GITHUB: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"^(?:https://(?:[^/@\s?#\\]+@)?(?:www\.)?github\.com/|(?:git@)?github\.com:|ssh://(?:git@)?github\.com/)([A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?)/([A-Za-z0-9._-]+)$",
        )
        .expect("GitHub URL pattern")
    });
    let url = url.trim_end_matches('/');
    let (git_url, clean) = match url.strip_suffix(".git") {
        Some(stripped) => (url.to_string(), stripped),
        None => (format!("{url}.git"), url),
    };
    let cap = GITHUB.captures(clean)?;
    // Graphicle is stricter than upstream: `?`, `#` and `\` end a URL's
    // authority before an `@`, so `https://evil.example?@github.com/o/r`
    // names evil.example and is refused by the pattern; a repository named
    // `.git` would make its folder the owner folder's git directory, and a
    // trailing dot (`...`, `repo.`) names another folder on Windows.
    let repo = &cap[2];
    if repo.ends_with('.') || repo.eq_ignore_ascii_case(".git") {
        return None;
    }
    Some((git_url, cap[1].to_string(), cap[2].to_string()))
}

#[cfg(all(test, windows))]
mod windows_stop_tests {
    use super::{STOP, console_stop};
    use std::sync::atomic::Ordering;

    #[test]
    fn ctrl_c_and_ctrl_break_set_stop() {
        assert_eq!(console_stop(2), 0);
        assert!(!STOP.load(Ordering::Relaxed));
        assert_eq!(console_stop(0), 1);
        assert!(STOP.load(Ordering::Relaxed));
        STOP.store(false, Ordering::Relaxed);
        assert_eq!(console_stop(1), 1);
        assert!(STOP.load(Ordering::Relaxed));
        STOP.store(false, Ordering::Relaxed);
    }
}
/// `graphicle cycles` (Graphify 0.9.123, 867fff72, b1233c92): circular
/// import dependencies at the file level, shortest first.
pub fn cycles(a: &Args, out: &mut Output) -> Result<()> {
    check_flag_values("cycles", a)?;
    let max_length = a
        .number("max-length", 5)
        .map_err(|_| "--max-length must be an integer".to_string())?;
    let top = a
        .number("top", 20)
        .map_err(|_| "--top must be an integer".to_string())?;
    if max_length < 1 {
        return Err("--max-length must be >= 1".into());
    }
    if top < 0 {
        return Err("--top must be >= 0".into());
    }
    let gp = crate::cli_state::resolve(&a.graph());
    if !gp.exists() {
        return Err(format!("graph file not found: {}", gp.display()).into());
    }
    if gp.extension().and_then(|e| e.to_str()) != Some("json") {
        return Err("graph file must be a .json file".into());
    }
    let g = crate::serve_socket::shared_graph(&gp)?;
    let found = crate::analyze::find_import_cycles(&g, max_length, top)?;
    if a.flag("json") {
        out.value(&json!(found));
    } else {
        out.line(crate::analyze::format_import_cycles_text(&found));
    }
    Ok(())
}

#[cfg(test)]
mod clone_url_tests {
    use super::github_clone_target;

    /// Graphify 0.9.131 (#6047): traversal and non-GitHub URLs are refused.
    #[test]
    fn clone_rejects_traversal_and_non_github_urls() {
        for bad in [
            "https://github.com/../escape",
            "https://github.com/owner/..",
            "https://github.com/owner/.",
            "file:///tmp/github.com/owner/repo",
            "https://evil.example/github.com/owner/repo",
            "ssh://untrusted.example/github.com/owner/repo",
            "ext::sh -c touch% /tmp/pwned github.com/owner/repo",
            "https://evil.example?@github.com/owner/repo",
            "https://evil.example#@github.com/owner/repo",
            "http://127.0.0.1:8080\\@github.com/owner/repo",
            "https://github.com/owner/.git.git",
            "https://github.com/owner/.GIT",
            "https://github.com/owner/...",
            "https://github.com/owner/repo.",
        ] {
            assert_eq!(github_clone_target(bad), None, "{bad}");
        }
    }

    #[test]
    fn clone_accepts_valid_github_urls() {
        for (url, git_url, owner, repo) in [
            (
                "https://github.com/Graphify-Labs/graphify",
                "https://github.com/Graphify-Labs/graphify.git",
                "Graphify-Labs",
                "graphify",
            ),
            (
                "https://www.github.com/Graphify-Labs/graphify",
                "https://www.github.com/Graphify-Labs/graphify.git",
                "Graphify-Labs",
                "graphify",
            ),
            (
                "https://github.com/vercel/next.js.git",
                "https://github.com/vercel/next.js.git",
                "vercel",
                "next.js",
            ),
            (
                "git@github.com:Graphify-Labs/graphify.git",
                "git@github.com:Graphify-Labs/graphify.git",
                "Graphify-Labs",
                "graphify",
            ),
            (
                "ssh://git@github.com/a/b",
                "ssh://git@github.com/a/b.git",
                "a",
                "b",
            ),
            ("ssh://github.com/a/b", "ssh://github.com/a/b.git", "a", "b"),
            ("github.com:a/b", "github.com:a/b.git", "a", "b"),
            (
                "https://TOKEN@github.com/a/b",
                "https://TOKEN@github.com/a/b.git",
                "a",
                "b",
            ),
        ] {
            assert_eq!(
                github_clone_target(url),
                Some((git_url.to_string(), owner.to_string(), repo.to_string())),
                "{url}"
            );
        }
        assert_eq!(
            github_clone_target("http://github.com/Graphify-Labs/graphify"),
            None
        );
    }

    #[test]
    fn read_confined_root_marker_enforces_size_type_unc_and_ceiling() {
        let dir = tempfile::tempdir().unwrap();
        let top = crate::fsutil::plain_root(&dir.path().canonicalize().unwrap());
        let proj = top.join("proj");
        let sub = proj.join("sub");
        let outside = top.join("outside");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let marker = proj.join(".graphicle/.graphicle_root");
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();

        let bom_sub = format!("\u{feff}{}\n", sub.display());
        std::fs::write(&marker, bom_sub).unwrap();
        assert_eq!(
            super::read_confined_root_marker(&marker, &proj),
            Some(sub.clone())
        );

        std::fs::write(&marker, outside.display().to_string()).unwrap();
        assert_eq!(super::read_confined_root_marker(&marker, &proj), None);

        let traversal = format!("{}/../outside", proj.display());
        std::fs::write(&marker, traversal).unwrap();
        assert_eq!(super::read_confined_root_marker(&marker, &proj), None);

        std::fs::write(&marker, "//server/share/repo").unwrap();
        assert_eq!(super::read_confined_root_marker(&marker, &proj), None);

        std::fs::write(&marker, "a".repeat(4097)).unwrap();
        assert_eq!(super::read_confined_root_marker(&marker, &proj), None);

        #[cfg(unix)]
        {
            let escaping_link = proj.join("escape_dir");
            std::os::unix::fs::symlink(&outside, &escaping_link).unwrap();
            std::fs::write(&marker, "escape_dir").unwrap();
            assert_eq!(super::read_confined_root_marker(&marker, &proj), None);
            let _ = std::fs::remove_file(&escaping_link);

            let _ = std::fs::remove_file(&marker);
            let target = outside.join("real_marker");
            std::fs::write(&target, sub.display().to_string()).unwrap();
            std::os::unix::fs::symlink(&target, &marker).unwrap();
            assert_eq!(super::read_confined_root_marker(&marker, &proj), None);
        }
    }

    #[test]
    fn a_server_open_to_other_computers_without_a_key_is_told() {
        let bind = |host: &str| std::net::TcpListener::bind((host, 0)).unwrap();
        assert!(super::open_server_warning(&bind("127.0.0.1"), None).is_none());
        let open = bind("0.0.0.0");
        assert!(super::open_server_warning(&open, None).is_some());
        assert!(super::open_server_warning(&open, Some(" ")).is_some());
        assert!(super::open_server_warning(&open, Some("key")).is_none());
    }
}
