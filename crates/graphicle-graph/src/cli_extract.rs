// Adapted from Graphify 0.9.132 (2229fd58), Apache-2.0; see NOTICE.md.
// Upstream: graphify/__main__.py, graphify/cli.py
//! Headless AST/semantic extraction, cache checkpoints, merge and manifest commit.
use crate::{
    Result, build,
    cache::{ExtractionCache, Prompt, SemanticOptions},
    cli::{Args, Output, expand},
    cli_state::{self as state, ar, strings},
    detect, extract, fsutil, llm, paths,
    record::Attributes,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    path::{Path, PathBuf},
};
fn empty() -> Value {
    json!({"nodes":[],"edges":[],"hyperedges":[],"input_tokens":0,"output_tokens":0})
}
/// Put `records`, the AST edges an extract left as compact records, in front
/// of the edges `data` holds, as JSON objects: the extraction as a reader of
/// JSON edges takes it.
fn with_json_edges(data: &mut Value, records: Vec<Attributes>) {
    if records.is_empty() {
        return;
    }
    let rest = match data["edges"].take() {
        Value::Array(rest) => rest,
        _ => Vec::new(),
    };
    let mut edges = Vec::with_capacity(records.len() + rest.len());
    edges.extend(records.into_iter().map(Value::from));
    edges.extend(rest);
    data["edges"] = Value::Array(edges);
}

/// `extract --dry-run` (opt-in, beyond the upstream port): what a full extract would
/// send to the LLM, without calling it, writing a graph or persisting
/// `--docs`/`--routes`/`--exclude` (detection still records its file-stat
/// cache). Token counts are the packer's estimate
/// (characters / 4, plus the prompt of every call); output tokens are not
/// estimated.
#[allow(clippy::too_many_arguments)]
fn dry_run(
    a: &Args,
    out: &mut Output,
    code: &[PathBuf],
    semantic: &[PathBuf],
    cfg: &crate::llm_config::Configuration,
    d: &mut build::Diagnostics,
    budget: i64,
    deep: bool,
    force: bool,
    target: &Path,
    out_root: &Path,
) -> Result<()> {
    let paths = semantic
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let uncached = if force || paths.is_empty() {
        paths.clone()
    } else {
        let options = SemanticOptions {
            root: target.to_path_buf(),
            cache_root: Some(out_root.to_path_buf()),
            mode: deep.then(|| "deep".into()),
            prompt: Some(Prompt::Text(llm::extraction_system(deep))),
            ..Default::default()
        };
        strings(&ExtractionCache::default().check_semantic(&paths, &options)?[3])
    };
    let mut packer = crate::llm_source::TokenPacker::default();
    let units = packer.expand(
        &uncached
            .iter()
            .map(|p| crate::file_slice::Unit::Path(PathBuf::from(p)))
            .collect::<Vec<_>>(),
    )?;
    let calls = if units.is_empty() {
        0
    } else {
        packer.pack(&units, budget, false)?.len()
    };
    let content = units.iter().map(|u| packer.estimate(u, false)).sum::<i64>();
    let prompt = (llm::extraction_system(deep).chars().count() as i64 + 3) / 4;
    let input = content + prompt * calls as i64;
    out.line(format!(
        "[graphicle extract] dry run: {} files for the AST pass (no LLM); {} of {} semantic files need the LLM ({} cached) in {calls} calls, about {input} input tokens",
        code.len(),
        uncached.len(),
        semantic.len(),
        semantic.len() - uncached.len(),
    ));
    let backend = a
        .get("backend")
        .map(str::to_string)
        .or_else(|| cfg.detect_backend(d).ok().flatten());
    match backend {
        Some(b) => out.line(format!(
            "[graphicle extract] input at {b} prices: about ${:.2} (output tokens not estimated); nothing was sent",
            cfg.estimate_cost(&b, input as f64, 0.0)
        )),
        None => out.line(
            "[graphicle extract] no LLM backend configured: pass --backend NAME for a price; nothing was sent",
        ),
    }
    Ok(())
}
fn paths_for(data: &Value, key: &str) -> Vec<PathBuf> {
    strings(&data[key]).into_iter().map(PathBuf::from).collect()
}
fn tokens(v: &Value, key: &str) -> i64 {
    v[key].as_i64().unwrap_or(0)
}
/// `_record_extract_cost` (Graphify 0.9.96, #1769): add this run's token use
/// to `cost.json`, the ledger the skill writes. A ledger that does not read
/// as `{"runs": [...], "total_input_tokens": int, "total_output_tokens":
/// int}` is left alone rather than replaced with one run.
pub(crate) fn record_extract_cost(
    out_dir: &Path,
    input_tokens: i64,
    output_tokens: i64,
    files: i64,
    stderr: &mut Vec<String>,
) {
    let cost_path = out_dir.join("cost.json");
    let mut cost = json!({"runs": [], "total_input_tokens": 0, "total_output_tokens": 0});
    if cost_path.exists() {
        let read = std::fs::read_to_string(&cost_path)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| e.to_string()))
            .and_then(|mut v| {
                let Some(o) = v.as_object_mut() else {
                    return Err("unexpected layout".to_string());
                };
                o.entry("runs").or_insert(json!([]));
                o.entry("total_input_tokens").or_insert(json!(0));
                o.entry("total_output_tokens").or_insert(json!(0));
                let int = |k: &str| o[k].as_i64().is_some() && !o[k].is_boolean();
                if !o["runs"].is_array()
                    || !int("total_input_tokens")
                    || !int("total_output_tokens")
                {
                    return Err("unexpected layout".to_string());
                }
                Ok(v)
            });
        match read {
            Ok(v) => cost = v,
            Err(e) => {
                stderr.push(format!(
                    "[graphicle extract] warning: could not read {}, not updating it: {e}",
                    cost_path.display()
                ));
                return;
            }
        }
    }
    cost["runs"].as_array_mut().unwrap().push(json!({
        "date": crate::python_datetime::DateTime::now().isoformat(),
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "files": files,
    }));
    for (k, n) in [
        ("total_input_tokens", input_tokens),
        ("total_output_tokens", output_tokens),
    ] {
        cost[k] = json!(cost[k].as_i64().unwrap_or(0) + n);
    }
    if let Err(e) = crate::paths::write_output_json(&cost_path, &cost, Some(2), false) {
        stderr.push(format!(
            "[graphicle extract] warning: could not write {}: {e}",
            cost_path.display()
        ));
    }
}
fn context(
    existing: &Value,
    root: &Path,
    files: &Value,
    code: &[PathBuf],
) -> (Vec<Value>, Vec<Value>) {
    let identity = |s: &str| crate::cache_paths::normalize(&root.join(s));
    let mut live = files
        .as_object()
        .into_iter()
        .flatten()
        .flat_map(|(_, v)| strings(v))
        .map(|s| identity(&s))
        .collect::<BTreeSet<_>>();
    for p in code {
        live.remove(&identity(&p.to_string_lossy()));
    }
    let mut ns = vec![];
    let mut es = vec![];
    for n in ar(&existing["nodes"]) {
        if !build::truthy(&n["id"])
            || !build::is_ast_tier(n)
            || !n["source_file"]
                .as_str()
                .is_some_and(|s| live.contains(&identity(s)))
        {
            continue;
        }
        let mut c = json!({});
        for k in ["id", "label", "source_file", "file_type", "type"] {
            c[k] = n[k].clone();
        }
        // `--routes`: requests in re-extracted files reach stored routes.
        if n["node_kind"] == "route" {
            for k in ["node_kind", "route_method", "route_path"] {
                c[k] = n[k].clone();
            }
        }
        // Keep bounded resolver identity for unchanged nodes; these markers
        // cannot be reconstructed from labels.
        for k in [
            "_callable",
            "_callable_class",
            "_elixir_module",
            "_rust_impl_key",
            "_rust_declaration_count",
            "_ts_public_twin",
            "_py_property",
            "_java_ret",
            "_java_type",
            "_java_anonymous",
            "_ts_fields",
            "_ts_static_fields",
            "_ts_property_shape",
            "_ts_required_direct_methods",
            "_py_fixture",
            "_cpp_qualified",
            "_cpp_class_kind",
            "_cpp_fields",
            "_cpp_reconcile_files",
            "_cpp_member_records",
            "_cpp_lookup",
            "_cpp_field_positions",
            "_cpp_type_bindings",
            "_cpp_include_positions",
            "_cpp_include_paths",
            "_py_return_type",
            "_go_fields",
            "_go_field_names",
            "_go_package_path",
        ] {
            // C++ lookup facts are kept even when empty: an empty field
            // table still proves a class body (Graphify 0.9.105).
            let value = &n[k];
            if build::truthy(value)
                || (k.starts_with("_cpp_") && (value.is_object() || value.is_array()))
            {
                c[k] = n[k].clone();
            }
        }
        let mut metadata = json!({});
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
            // Erlang remote-call resolution keys (#3714, 0.9.66): an unchanged
            // callee module keeps module/name/arity on incremental rebuilds.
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
            if let Some(v) = n["metadata"].get(k) {
                metadata[k] = v.clone();
            }
        }
        if !metadata.as_object().unwrap().is_empty() {
            c["metadata"] = metadata;
        }
        ns.push(c);
    }
    for e in ar(existing.get("links").unwrap_or(&existing["edges"])) {
        // Import edges come too (0.9.91): a TS field inherited from an
        // unchanged file is typed by that file's imports, as in a full build.
        // A `references` edge with context `return_type` comes too
        // (Graphify 0.9.96, #4726): it types a method result for member
        // calls in re-extracted files.
        // Go `embeds` edges and `type_constraint` references complete an
        // unchanged interface's method set, which interface dispatch matches
        // against (Graphify 0.9.128, c4aa7646).
        let return_type = e["relation"] == "references"
            && matches!(
                e["context"].as_str(),
                Some("return_type" | "type_constraint")
            );
        if !(return_type
            || [
                "contains",
                "method",
                "inherits",
                "imports",
                "imports_from",
                "embeds",
                // An enum member is no type and no call target.
                "case_of",
            ]
            .contains(&e["relation"].as_str().unwrap_or("")))
            || !build::is_ast_tier(e)
            || !e["source_file"]
                .as_str()
                .is_some_and(|s| live.contains(&identity(s)))
        {
            continue;
        }
        let mut c = json!({});
        for k in ["source", "target", "relation", "source_file"] {
            c[k] = e[k].clone();
        }
        // An unconditional include still proves a C++ fold (Graphify
        // 0.9.106, dd8a3148).
        if build::truthy(&e["_cpp_include_proof"])
            && !build::truthy(&e["metadata"]["cpp_conditions"])
        {
            c["_cpp_include_proof"] = json!(true);
        }
        // An include's line maps it to its byte position in the C++
        // type lookup (Graphify 0.9.106, 6edd017f).
        if e["relation"] == "imports" && e["source_location"].is_string() {
            c["source_location"] = e["source_location"].clone();
        }
        // A package __init__.py's re-exports, for `pkg.Name()` calls
        // (Graphify 0.9.130, #6030).
        if e["relation"] == "imports" && e["_python_reexport_names"].is_array() {
            c["_python_reexport_names"] = e["_python_reexport_names"].clone();
        }
        if return_type {
            c["context"] = e["context"].clone();
        }
        if e["metadata"]["ruby_superclass_ref"].is_string() {
            c["metadata"] = json!({"ruby_superclass_ref":e["metadata"]["ruby_superclass_ref"]});
            if e["metadata"]["ruby_lexical_scopes"]
                .as_array()
                .is_some_and(|a| a.iter().all(Value::is_string))
            {
                c["metadata"]["ruby_lexical_scopes"] = e["metadata"]["ruby_lexical_scopes"].clone();
            }
        }
        es.push(c);
    }
    (ns, es)
}
/// `_context_salted_stub_ids` over the stored graph for the files
/// [`context`] reads as live (Graphify 0.9.127, #5800).
fn context_stub_ids(existing: &Value, root: &Path, files: &Value, code: &[PathBuf]) -> Vec<String> {
    let identity = |s: &str| {
        crate::cache_paths::normalize(&root.join(s))
            .to_string_lossy()
            .into_owned()
    };
    let mut live = files
        .as_object()
        .into_iter()
        .flatten()
        .flat_map(|(_, v)| strings(v))
        .map(|s| identity(&s))
        .collect::<BTreeSet<_>>();
    for p in code {
        live.remove(&identity(&p.to_string_lossy()));
    }
    let edges = if existing.get("links").is_some() {
        ar(&existing["links"])
    } else {
        ar(&existing["edges"])
    };
    crate::watch::context_salted_stub_ids(
        ar(&existing["nodes"]),
        edges,
        &|s: &str| (!s.is_empty()).then(|| identity(s)),
        root,
        &live,
    )
    .into_iter()
    .collect()
}
/// The warning for a semantic pass that returned fewer files than it was sent
/// (#3105). When none of its chunks was truncated or hollow, the model simply
/// did not address every file, and re-sending the same chunk reproduces the
/// omission, so the warning says it is a coverage gap at this chunk size
/// (Graphify 0.9.85, #4101).
fn incomplete_semantic_warning(omitted: usize, truncated: usize) -> String {
    let note = if omitted > 0 && truncated == 0 {
        " None of this run's chunks came back truncated — the model returned complete, well-formed responses that simply did not address every file. Retrying with the same --token-budget will likely omit the same files again; try a smaller --token-budget to split the corpus into more, smaller chunks."
    } else {
        ""
    };
    format!(
        "[graphicle extract] semantic extraction is incomplete: {omitted} dispatched file(s) produced no nodes and {truncated} came back truncated or hollow.{note} The shrink guard stays armed for this write; pass --allow-partial to overwrite a larger existing graph anyway."
    )
}
pub fn run(a: &Args, out: &mut Output) -> Result<()> {
    let has_path = a.positional(0).is_some();
    if !has_path && a.get("postgres").is_none() {
        return Err("must specify a path to scan or a --postgres DSN".into());
    }
    let target = state::resolve(&expand(a.positional(0).unwrap_or(".")));
    // Resolving keeps a link to another machine as spelled; looking at the
    // folder through it would connect there (GHSA-g6c9-j4vm-mwq4). A folder
    // the user chose on a share is still used.
    if crate::fsutil::chosen_folder_leads_away(&target) {
        return Err(format!(
            "{} leads to another machine through a symbolic link; it is not scanned",
            target.display()
        )
        .into());
    }
    if !target.exists() {
        return Err(format!("path not found: {}", target.display()).into());
    }
    if a.flag("no-dedup") && a.flag("dedup-llm") {
        return Err("--no-dedup and --dedup-llm are mutually exclusive".into());
    }
    if a.get("mode").is_some_and(|s| s != "deep") {
        return Err(format!(
            "unknown --mode '{}'. Available: deep",
            a.get("mode").unwrap()
        )
        .into());
    }
    let workers = a
        .get("max-workers")
        .map(|_| a.positive("max-workers", 1))
        .transpose()?;
    let budget = a.positive("token-budget", 60000)?;
    let concurrency = a.positive("max-concurrency", 4)?;
    let timeout = a.positive_float("api-timeout", 600.0)?;
    let resolution = a.positive_float("resolution", 1.0)?;
    let exclude_hubs = a
        .get("exclude-hubs")
        .map(|_| a.float("exclude-hubs", 0.0))
        .transpose()?;
    let force = crate::cli::force(a);
    let deep = a.get("mode") == Some("deep");
    let code_only = a.flag("code-only");
    let allow_partial = a.flag("allow-partial");
    // Write a graph that is smaller because dedup merged nodes; a deleted
    // file never needs this flag (#3774).
    let allow_dedup_shrink = a.flag("allow-dedup-shrink");
    let out_root = state::resolve(&a.path("out", a.path("output", &target)));
    let dir = out_root.join(paths::OUT_DIR.as_str());
    // The output folder can come with the repository: one that is, holds or
    // lies below a link to another machine is not used, before anything is
    // made, read or written there (GHSA-g6c9-j4vm-mwq4).
    if crate::fsutil::output_leads_away(&dir) {
        return Err(format!(
            "{} leads to another machine; nothing is read or written there",
            dir.display()
        )
        .into());
    }
    fs::create_dir_all(&dir).map_err(crate::Error::from)?;
    let effective_excludes = if a.all("exclude").is_empty() {
        crate::watch::build_excludes(&dir)
    } else {
        a.all("exclude")
    };
    let gitignore = !a.flag("no-gitignore") && crate::watch::build_gitignore(&dir);
    // A dry run leaves nothing a later build would read.
    let dry_run_only = a.flag("dry-run");
    if !dry_run_only {
        crate::watch::write_config(
            &dir,
            &a.all("exclude"),
            a.flag("no-gitignore").then_some(false),
        );
    }
    let docs = a.flag("docs") || crate::watch::build_docs(&dir);
    if a.flag("docs") && !dry_run_only {
        crate::watch::write_flag_config(&dir, "docs");
    }
    if docs {
        crate::extractors::rst::ENABLED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    if a.flag("routes") && !dry_run_only {
        crate::watch::write_flag_config(&dir, "routes");
    }
    // The scope a later hook, update or watch rebuild keeps (Graphify
    // 0.9.101, #4923).
    if a.flag("code-only") && !dry_run_only {
        crate::watch::write_flag_config(&dir, "code_only");
    }
    if a.flag("routes") || crate::watch::build_flag(&dir, "routes") {
        crate::extractors::routes::ENABLED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let graph_path = dir.join("graph.json");
    let manifest_path = dir.join("manifest.json");
    let incremental = has_path && graph_path.exists() && !force;
    let merge_existing = incremental || (code_only && graph_path.exists());
    let mut d = build::Diagnostics::default();
    let mut stages = state::StageTimer::new(a.flag("timing"));
    let opts = detect::DetectOptions {
        google_workspace: a.flag("google-workspace").then_some(true),
        extra_excludes: effective_excludes,
        gitignore,
        cache_root: Some(out_root.clone()),
        ..Default::default()
    };
    let mut detector = detect::Detector::default();
    // A stored graph is parsed while the corpus is detected (the stale-source
    // check below reads it); neither depends on the other.
    let (detection, stored) = std::thread::scope(|scope| {
        let stored = (has_path && graph_path.exists())
            .then(|| scope.spawn(|| state::read_graph(&graph_path)));
        let detection = if !has_path {
            Ok(json!({}))
        } else if incremental {
            detector.detect_incremental(&target, &manifest_path, "both", &opts)
        } else {
            detector.detect(&target, &opts)
        };
        let stored = stored.map(|h| {
            h.join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        });
        (detection, stored)
    });
    let detection = detection?;
    // Most of the corpus has no extractor (Graphify 0.9.103, #2942).
    if let Some(warning) = detection["unclassified_warning"].as_str() {
        out.line(format!("[graphicle extract] warning: {warning}"));
    }
    let total_files = detection["total_files"].as_i64().unwrap_or(0);
    // Paths the ignore rules skipped, a pruned folder once (Graphify
    // 0.9.102), so missing source can be traced to a rule.
    let mut ignored: Vec<&str> = detection["ignored"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    ignored.sort();
    if !ignored.is_empty() {
        let examples = ignored
            .iter()
            .take(3)
            .map(|entry| {
                let mut rel = Path::new(entry)
                    .strip_prefix(&target)
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|_| entry.replace('\\', "/"));
                if entry.ends_with(std::path::MAIN_SEPARATOR) && !rel.ends_with('/') {
                    rel.push('/');
                }
                crate::python_compat::repr_string(&rel)
            })
            .collect::<Vec<_>>()
            .join(", ");
        let more = if ignored.len() > 3 {
            format!(" (+{} more)", ignored.len() - 3)
        } else {
            String::new()
        };
        out.line(format!(
            "[graphicle extract] {} path(s) ignored by ignore rules (pruned directories count once): {examples}{more}",
            ignored.len()
        ));
        out.line(format!(
            "[graphicle extract] Review ignore rules if source is missing; {}; .graphicleignore and --exclude still apply.",
            if gitignore {
                "--no-gitignore bypasses VCS ignore rules only"
            } else {
                "VCS ignore rules disabled"
            }
        ));
    }
    let files = detection.get("files").cloned().unwrap_or(json!({}));
    let selection = if incremental {
        &detection["new_files"]
    } else {
        &files
    };
    let mut code = paths_for(selection, "code");
    let mut semantic = ["document", "paper", "image"]
        .iter()
        .flat_map(|k| paths_for(selection, k))
        .collect::<Vec<_>>();
    let mut prune = strings(&detection["deleted_files"]);
    prune.extend(strings(&detection["excluded_files"]));
    // The sources of the stored graph that left the scan (filtered for
    // import() placeholders after the AST pass).
    let mut graph_stale: Vec<String> = vec![];
    let mut seen = files
        .as_object()
        .into_iter()
        .flatten()
        .flat_map(|(_, v)| strings(v))
        .collect::<BTreeSet<_>>();
    seen.extend(strings(&detection["unclassified"]));
    // `--routes` (see `extractors::routes`): what the stored routes' paths
    // depend on outside their own files.
    let mut route_mounts = None;
    if graph_path.exists() {
        let stored = stored.unwrap_or_else(|| state::read_graph(&graph_path));
        if incremental
            && crate::extractors::routes::enabled()
            && let Ok(graph) = &stored
        {
            route_mounts = Some(crate::extractors::routes::stored_mounts(graph, |s| {
                target.join(s)
            }));
        }
        let (stale, kept) =
            state::stale_sources_in(stored, &graph_path, &target, &seen, &detection);
        graph_stale.clone_from(&stale);
        prune.extend(stale);
        if kept > 0 {
            out.warn(format!("[graphicle] fail-closed: kept node(s) from {kept} source file(s) that left the scan corpus but still exist on disk"));
        }
    }
    if incremental {
        code.extend(
            state::zero_sources(
                &graph_path,
                &target,
                &strings(&detection["unchanged_files"]["code"]),
                false,
                Some(&manifest_path),
            )
            .into_iter()
            .map(PathBuf::from),
        );
        let unchanged = ["document", "paper", "image"]
            .iter()
            .flat_map(|k| strings(&detection["unchanged_files"][*k]))
            .collect::<Vec<_>>();
        semantic.extend(
            state::zero_sources(&graph_path, &target, &unchanged, true, None)
                .into_iter()
                .map(PathBuf::from),
        );
        code = crate::extractors::terraform::refresh_terraform_paths(
            &code,
            &paths_for(&files, "code"),
            &prune.iter().map(PathBuf::from).collect::<Vec<_>>(),
        );
        // A change that can move routes declared in unchanged files
        // re-extracts every code file, so their paths match a full extract.
        if let Some(mounts) = &route_mounts {
            let changed = code
                .iter()
                .cloned()
                .chain(
                    prune
                        .iter()
                        .flat_map(|p| [PathBuf::from(p), target.join(p)]),
                )
                .collect::<Vec<_>>();
            if mounts.moved_by(&changed) {
                code = paths_for(&files, "code");
                out.line("[graphicle extract] route mounts changed: re-extracting every code file");
            }
        }
    }
    // An unchanged importer may resolve differently after a resolver input
    // changed: the code corpus is re-extracted without the stored graph's
    // context, while the existing graph and its semantic layer are still
    // merged (Graphify 0.9.122, #5533).
    let refresh_js = build::truthy(&detection["resolution_inputs_changed"]);
    if refresh_js {
        out.line("[graphicle extract] JS/TS resolution inputs changed; re-extracting all code.");
        code = paths_for(&files, "code");
    }
    if code_only {
        semantic.clear();
    } else if deep && incremental {
        semantic = ["document", "paper", "image"]
            .iter()
            .flat_map(|k| paths_for(&files, k))
            .collect();
    }
    // Opt-in beyond the upstream port (`--docs`, kept for `update`/`watch`): Markdown
    // and reStructuredText pages are extracted without an LLM and their
    // mentions linked to code, as `update` already does for Markdown. In a
    // full extract they are no longer sent to the LLM; PDFs, images and
    // other documents still are.
    if code_only && docs {
        let pages = paths_for(selection, "document")
            .into_iter()
            .filter(|p| extract::get_extractor(p).is_some())
            .collect::<Vec<_>>();
        code.extend(pages);
    } else if docs {
        let (pages, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut semantic)
            .into_iter()
            .partition(|p| extract::get_extractor(p).is_some());
        semantic = rest;
        code.extend(pages);
    }
    out.line(format!(
        "[graphicle extract] {} code and {} semantic files{}",
        code.len(),
        semantic.len(),
        if incremental {
            " changed (incremental)"
        } else {
            " found"
        }
    ));
    stages.mark("detect", &mut d.stderr);
    let mut cfg = crate::llm_config::Configuration::from_environment(&mut d);
    if a.flag("dry-run") {
        return dry_run(
            a, out, &code, &semantic, &cfg, &mut d, budget, deep, force, &target, &out_root,
        );
    }
    if a.get("api-timeout").is_some() {
        cfg.env
            .insert("GRAPHICLE_API_TIMEOUT".into(), timeout.to_string());
    }
    let mut needs_llm = !semantic.is_empty() || a.flag("dedup-llm");
    let backend = match a.get("backend") {
        Some(name) => Some(name.to_string()),
        // GRAPHICLE_BACKEND=none (Graphify 0.9.92, #4361): keep the local AST
        // pass and skip every LLM step, rather than failing or quietly
        // choosing a cloud provider. Reported like --code-only.
        None if needs_llm && cfg.backend_disabled_by_env() => {
            out.line(format!(
                "[graphicle extract] GRAPHICLE_BACKEND=none: skipping LLM work ({} non-code file(s) and LLM dedup kept out); indexing code only.",
                semantic.len()
            ));
            semantic.clear();
            needs_llm = false;
            None
        }
        None if needs_llm => {
            let (backend, source) = cfg
                .detect_backend_with_source(&mut d)
                .unwrap_or_else(|_| (None, String::new()));
            // Name the setting that chose the backend, so sending the corpus
            // to a cloud provider is never a surprise.
            if let Some(name) = &backend
                && source.starts_with("auto-detected")
            {
                out.line(format!(
                    "[graphicle] using backend '{name}' ({source}); pass --backend or set GRAPHICLE_BACKEND to choose explicitly, or GRAPHICLE_BACKEND=none to disable LLM work."
                ));
            }
            backend
        }
        None => None,
    };
    if let Some(name) = &backend {
        cfg.backend(name)?;
    }
    if needs_llm && backend.is_none() {
        return Err("no LLM backend configured; set an API key or pass --code-only for local AST extraction".into());
    }
    let mut runtime = llm::Runtime::new(cfg);
    let mut incomplete = !ar(&detection["walk_errors"]).is_empty();
    // The AST pass alone: a refresh whose pass was incomplete keeps the
    // previous manifest, so the next run refreshes again (#5533).
    let mut ast_incomplete = incomplete;
    let mut ast = empty();
    // The AST edges assembly left as compact records: they stay beside `ast`
    // (whose `edges` is then empty) and come before every other edge.
    let mut ast_records = Vec::new();
    // An update that only deletes a file can still break a C++ fold group,
    // so it reads the stored graph too (Graphify 0.9.106, dd8a3148).
    if !code.is_empty() || (incremental && graph_path.exists()) {
        let existing = if incremental {
            state::read_graph(&graph_path)?
        } else {
            Value::Null
        };
        // Unchanged files re-extracted only because a neighbour changed:
        // their AST cache entry would replay the old resolution (Graphify
        // 0.9.126, #5722).
        let mut neighbour_partners: Vec<PathBuf> = vec![];
        // A C++ fold is proved again from all its live files.
        if incremental {
            code = crate::cpp_reconcile::cpp_reconciliation_paths(
                &code,
                ar(&existing["nodes"]),
                &target,
                Some(&paths_for(&files, "code")[..]),
                &prune.iter().map(PathBuf::from).collect::<Vec<_>>(),
            );
            // Files whose ids collide with a changed or deleted one are
            // salted apart only when extracted in one batch (Graphify
            // 0.9.121, 5867b1f6).
            let identity = |sf: &str| {
                (!sf.is_empty()).then(|| {
                    crate::detect_ignore::absolute_lexical(&target.join(sf))
                        .to_string_lossy()
                        .replace('\\', "/")
                })
            };
            // A source only the graph still names is gone too (Graphify
            // 0.9.124, #5636).
            let gone = strings(&detection["deleted_files"])
                .into_iter()
                .chain(strings(&detection["excluded_files"]))
                .chain(graph_stale.iter().cloned())
                .filter_map(|p| identity(&p))
                .collect();
            let before_partners = code.len();
            let partners = crate::watch::id_collision_partners(
                &code,
                &gone,
                &paths_for(&files, "code"),
                ar(&existing["nodes"]),
                &identity,
                &target,
                &|_| false,
                if existing.get("links").is_some() {
                    ar(&existing["links"])
                } else {
                    ar(&existing["edges"])
                },
            );
            code.extend(partners);
            let after_collision = code.len();
            // Importers of a deleted file keep their unresolved
            // placeholders (Graphify 0.9.124, #5638).
            let links = if existing.get("links").is_some() {
                ar(&existing["links"])
            } else {
                ar(&existing["edges"])
            };
            let importers = crate::watch::deleted_import_partners(
                &code,
                &gone,
                &paths_for(&files, "code"),
                ar(&existing["nodes"]),
                links,
                &identity,
                &|_| false,
            );
            code.extend(importers);
            // Importers waiting on a placeholder an added file may satisfy
            // (Graphify 0.9.125, #5651).
            let added = crate::watch::added_import_partners(
                &code,
                &paths_for(&files, "code"),
                ar(&existing["nodes"]),
                links,
                &identity,
                &|_| false,
            );
            code.extend(added);
            // Unchanged Go files of a changed file's package whose
            // same-package reference it adds or drops (Graphify 0.9.132,
            // #6123).
            let go_package = crate::watch::go_package_partners(
                &code[..before_partners],
                &gone,
                &paths_for(&files, "code"),
                ar(&existing["nodes"]),
                links,
                &identity,
                &|_| false,
                &code,
            );
            code.extend(go_package);
            // Importers whose import an added JS/TS file now resolves
            // instead (Graphify 0.9.126, #5724).
            let shadowed = crate::watch::js_shadowed_importers(
                &code,
                &paths_for(&files, "code"),
                ar(&existing["nodes"]),
                links,
                &identity,
                &|_| false,
            );
            code.extend(shadowed);
            // Python importers an added module or package now shadows or
            // joins (Graphify 0.9.127, 4cb0331c).
            let py_shadowed = crate::watch::py_shadowed_importers(
                &code,
                &paths_for(&files, "code"),
                ar(&existing["nodes"]),
                links,
                &identity,
                &|_| false,
            );
            code.extend(py_shadowed);
            // Importers that resolved through a changed or deleted JS/TS
            // barrel (Graphify 0.9.124, #5636).
            let barrel_importers = crate::watch::js_barrel_importers(
                &code,
                &gone,
                &paths_for(&files, "code"),
                ar(&existing["nodes"]),
                links,
                &identity,
                &|_| false,
            );
            code.extend(barrel_importers);
            // A file the chain adds after the collision pass needs its own
            // collision partners, or it is re-extracted alone and loses the
            // salt a full build gives (Graphify 0.9.128, 9e1ea4f0).
            if code.len() > after_collision {
                let later = crate::watch::id_collision_partners(
                    &code,
                    &gone,
                    &paths_for(&files, "code"),
                    ar(&existing["nodes"]),
                    &identity,
                    &target,
                    &|_| false,
                    links,
                );
                // Right after the first collision pass, where upstream puts
                // them: names that several files declare are settled by the
                // order the files are extracted in.
                let rest = code.split_off(after_collision);
                code.extend(later);
                code.extend(rest);
            }
            neighbour_partners = code[before_partners..].to_vec();
        }
        let extracted = (!code.is_empty()).then(|| {
            let (ns, es) = if refresh_js {
                (vec![], vec![])
            } else {
                context(&existing, &target, &detection["unchanged_files"], &code)
            };
            // Sourceless stub ids an unchanged file holds salted with its
            // path: a re-extracted file referencing the same type salts its
            // copy as well (Graphify 0.9.127, #5800).
            let stub_ids = if refresh_js {
                vec![]
            } else {
                context_stub_ids(&existing, &target, &detection["unchanged_files"], &code)
            };
            extract::extract_assembled(
                &code,
                &extract::ExtractOptions {
                    root: Some(target.clone()),
                    cache_root: Some(out_root.clone()),
                    max_workers: workers.map(|n| n as usize),
                    resolution_context_nodes: ns,
                    resolution_context_edges: es,
                    resolution_context_stub_ids: stub_ids,
                    refresh_astro_cache: refresh_js || force,
                    refresh_paths: neighbour_partners,
                    ..Default::default()
                },
            )
        });
        match extracted {
            None => {}
            Some(Ok(assembled)) => (ast, ast_records) = assembled.into_parts(),
            Some(Err(e)) => {
                if !allow_partial {
                    return Err(format!("AST extraction failed: {e}").into());
                }
                out.warn(format!("AST extraction failed: {e}"));
                incomplete = true;
                ast_incomplete = true;
            }
        }
    }
    // An unresolved `import()` target is a node whose source_file is the
    // specifier, read above as a deleted file; the placeholders a full build
    // keeps stay out of the prune (Graphify 0.9.123, 01cbc526, fa1cdecf).
    if !graph_stale.is_empty() && graph_path.exists() {
        let emitted = ar(&ast["nodes"])
            .iter()
            .filter_map(|n| n["source_file"].as_str().map(str::to_string))
            .collect::<std::collections::BTreeSet<_>>();
        let placeholders = state::placeholder_stale_sources(
            &graph_path,
            &manifest_path,
            &target,
            &graph_stale,
            &emitted,
            &code,
        );
        if !placeholders.is_empty() {
            let detected = strings(&detection["deleted_files"])
                .into_iter()
                .chain(strings(&detection["excluded_files"]))
                .collect::<std::collections::BTreeSet<_>>();
            prune.retain(|p| detected.contains(p) || !placeholders.contains(p));
        }
    }
    let failed = strings(&ast["failed_sources"]);
    // Declined by design (0.9.94, #2879): stamped with `ast_empty`.
    let skipped = strings(&ast["skipped_sources"]);
    if !failed.is_empty() {
        // A failed source with no saved records in the existing graph (an
        // optional grammar never installed, say) has nothing for the shrink
        // guard to protect, so its failure alone does not arm it; one that
        // had records does (Graphify 0.9.112, #5245). An unreadable graph
        // keeps every failure protected.
        let key = |value: &str| {
            let p = Path::new(value);
            crate::extractors::resolution::resolved(&if p.is_absolute() {
                p.to_path_buf()
            } else {
                target.join(p)
            })
        };
        let protected = if !graph_path.exists() {
            false
        } else {
            match state::read_graph(&graph_path) {
                Ok(stored) => {
                    // The saved graph can come with the repository: its
                    // paths are resolved as a scan of the folder resolves
                    // them, so one on another machine is compared as
                    // spelled, never looked at (GHSA-g6c9-j4vm-mwq4).
                    let _scan = crate::fsutil::begin_scan(&target);
                    let saved = stored["nodes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|n| n["source_file"].as_str())
                        .filter(|sf| !sf.is_empty())
                        .map(key)
                        .collect::<std::collections::BTreeSet<_>>();
                    failed.iter().any(|sf| saved.contains(&key(sf)))
                }
                Err(_) => true,
            }
        };
        incomplete |= protected;
        let mut names = failed.clone();
        names.sort();
        out.warn(format!(
            "[graphicle extract] AST extraction incomplete for {} source(s): {}; failed sources will not replace saved AST records and remain pending for retry.",
            failed.len(),
            names.join(", ")
        ));
    }
    stages.mark("AST extract", &mut d.stderr);
    let mut cache = ExtractionCache::default();
    let mut sem = empty();
    let mut partial = vec![];
    let sem_options = SemanticOptions {
        root: target.clone(),
        cache_root: Some(out_root.clone()),
        mode: deep.then(|| "deep".into()),
        prompt: Some(Prompt::Text(llm::extraction_system(deep))),
        ..Default::default()
    };
    let semantic_paths = semantic
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let mut hits = 0;
    // The files served from the semantic cache this run, to tell a cached
    // replay from a fresh under-production in the shrink guard (Graphify
    // 0.9.105, #5083).
    let mut cached_semantic: BTreeSet<PathBuf> = BTreeSet::new();
    if !semantic.is_empty() {
        let uncached = if force {
            semantic_paths.clone()
        } else {
            let cached = cache.check_semantic(&semantic_paths, &sem_options)?;
            sem["nodes"] = cached[0].clone();
            sem["edges"] = cached[1].clone();
            sem["hyperedges"] = cached[2].clone();
            strings(&cached[3])
        };
        hits = semantic.len() - uncached.len();
        let uncached_set = uncached.iter().collect::<BTreeSet<_>>();
        cached_semantic = semantic_paths
            .iter()
            .filter(|p| !uncached_set.contains(p))
            .map(|p| fsutil::resolve_missing(Path::new(p)).unwrap_or_else(|_| PathBuf::from(p)))
            .collect();
        if !uncached.is_empty() {
            let files = uncached
                .iter()
                .map(|p| crate::file_slice::Unit::Path(PathBuf::from(p)))
                .collect::<Vec<_>>();
            let mut succeeded = 0;
            let mut total = 0;
            let options = crate::llm_extract::CorpusOptions {
                extract: crate::llm_extract::ExtractOptions {
                    backend: backend.clone(),
                    model: a.get("model").map(str::to_string),
                    root: target.clone(),
                    deep_mode: deep,
                    ..Default::default()
                },
                token_budget: Some(budget),
                max_concurrency: concurrency,
                cache_root: Some(out_root.clone()),
                ..Default::default()
            };
            let mut fresh = match runtime.extract_corpus(
                &files,
                &options,
                &mut cache,
                &mut d,
                &mut |progress| {
                    total = progress.total;
                    succeeded += 1;
                },
            ) {
                Ok(v) => v,
                Err(e) => {
                    out.warn(format!("semantic extraction failed: {e}"));
                    incomplete = true;
                    empty()
                }
            };
            if succeeded == 0 {
                return Err(format!(
                    "all semantic chunks failed for backend '{}' ({} uncached files)",
                    backend.as_deref().unwrap_or(""),
                    uncached.len()
                )
                .into());
            }
            incomplete |= succeeded < total;
            let (dropped, n) = crate::cache_paths::scope(&mut fresh, &target, Some(&uncached))?;
            if !dropped.is_empty() {
                out.warn(format!(
                    "Dropped {n} out-of-scope items attributed to {} undispatched files",
                    dropped.len()
                ));
            }
            partial = crate::llm_parse::partial_source_files(&fresh);
            // A chunk that came back hollow, unparseable or omitting some of
            // its files counted as succeeded, so it arms the shrink guard like
            // a crashed chunk (#3105).
            let omitted = ar(&fresh["uncovered_files"]).len();
            if omitted > 0 || !partial.is_empty() {
                incomplete = true;
                let truncated = partial.iter().collect::<BTreeSet<_>>().len();
                out.warn(incomplete_semantic_warning(omitted, truncated));
            }
            let mut save = sem_options.clone();
            save.allowed_source_files = Some(uncached);
            save.partial_source_files = Some(partial.clone());
            if let Err(e) = cache.save_semantic(
                ar(&fresh["nodes"]),
                ar(&fresh["edges"]),
                ar(&fresh["hyperedges"]),
                &save,
            ) {
                out.warn(format!("could not write semantic cache: {e}"));
            }
            crate::llm_parse::strip_partial_markers(&mut fresh);
            for k in ["nodes", "edges", "hyperedges"] {
                sem[k]
                    .as_array_mut()
                    .unwrap()
                    .extend_from_slice(ar(&fresh[k]));
            }
            for k in ["input_tokens", "output_tokens"] {
                sem[k] = json!(tokens(&sem, k) + tokens(&fresh, k));
            }
        }
    }
    if has_path {
        let mut live = HashSet::new();
        let pages = ["document", "paper", "image"]
            .iter()
            .flat_map(|kind| paths_for(&files, kind))
            .map(|p| target.join(p))
            .filter(|p| p.is_file())
            .collect::<Vec<_>>();
        let pages = pages.iter().map(PathBuf::as_path).collect::<Vec<_>>();
        let workers = crate::par::workers(workers.map(|n| n as usize));
        for hash in cache
            .file_hashes(&pages, &target, Some(&out_root), workers)
            .into_iter()
            .flatten()
        {
            live.insert(hash);
        }
        if let Err(e) = cache.prune(&out_root, &live) {
            out.warn(format!("could not prune semantic cache: {e}"));
        }
    }
    cache.flush();
    for warning in std::mem::take(&mut cache.warnings) {
        out.warn(warning);
    }
    stages.mark("semantic extract", &mut d.stderr);
    let pg = if let Some(dsn) = a.get("postgres") {
        crate::pg_introspect::introspect_postgres(Some(dsn))?
    } else {
        empty()
    };
    let cargo = if a.flag("cargo") {
        let manifest_missing = !crate::cargo_introspect::local_file(&target.join("Cargo.toml"))
            && crate::cargo_introspect::discover_root_manifest(&target).is_none();
        if manifest_missing {
            // #3677: a missing manifest degrades instead of aborting.
            out.line(
                "[graphicle extract] --cargo: no Cargo.toml at scan root, skipping crate edges",
            );
            empty()
        } else {
            crate::cargo_introspect::introspect_cargo(&target)?
        }
    } else {
        empty()
    };
    // Everything in `sem` is semantic tier, fresh results and cache hits
    // alike, so it is stamped before the merge (#2843): an unstamped item is
    // classified by the shape of its source_location, and a document node at
    // `L12` would read as AST and be deleted by the next incremental rebuild.
    llm::stamp_semantic_origin(&mut sem);
    let mut merged = empty();
    for key in ["nodes", "edges"] {
        // `ast` is not read again (only its counters below), so its records
        // move instead of being copied; the others are still read later.
        let mut all = match ast.get_mut(key).map(Value::take) {
            Some(Value::Array(items)) => items,
            _ => vec![],
        };
        all.extend(
            [&sem, &pg, &cargo]
                .iter()
                .flat_map(|r| ar(&r[key]).iter().cloned()),
        );
        merged[key] = Value::Array(all);
    }
    merged["hyperedges"] = sem["hyperedges"].clone();
    merged["extracted_sources"] = ast.get("extracted_sources").cloned().unwrap_or(json!([]));
    for k in ["input_tokens", "output_tokens"] {
        merged[k] = json!(tokens(&ast, k) + tokens(&sem, k));
    }
    let mut manifest = state::stamped(&files, &sem, &target, &partial, &failed, &[]);
    let mut handle_shrink = |shrink: &Value, out: &mut Output| -> Result<()> {
        if let Some(m) = shrink.as_object().filter(|m| !m.is_empty()) {
            // A degraded entry must not stay in the semantic cache: it would
            // be replayed on every later run while the guard keeps refusing
            // the write. It is removed even with --allow-partial, so the next
            // run re-extracts the source (Graphify 0.9.105, #5083).
            for source in m.keys() {
                cache.invalidate(&target.join(source), &sem_options.cache_options())?;
            }
            let key = |source: &String| {
                let p = target.join(source);
                fsutil::resolve_missing(&p).unwrap_or(p)
            };
            let (cached, fresh): (Vec<&String>, Vec<&String>) =
                m.keys().partition(|s| cached_semantic.contains(&key(s)));
            let list = |sources: &[&String]| {
                sources
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            out.warn(format!(
                "semantic extraction is incomplete: unverified semantic shrink for {}.",
                list(&m.keys().collect::<Vec<_>>())
            ));
            if !cached.is_empty() {
                out.warn(format!(
                    "{} was replayed from the semantic cache, not freshly extracted; its cache entry is removed so the next run re-extracts it. {}",
                    list(&cached),
                    if allow_partial {
                        "--allow-partial was passed, so the degraded replay is written over the existing graph and the prior nodes are dropped."
                    } else {
                        "Do not pass --allow-partial here: it would write the degraded replay over the larger existing graph and drop the prior nodes."
                    }
                ));
            }
            if !fresh.is_empty() && !allow_partial {
                out.warn("The shrink guard stays armed for this write; pass --allow-partial to overwrite a larger existing graph anyway.");
            }
            if !allow_partial {
                incomplete = true;
                manifest = state::stamped(
                    &files,
                    &sem,
                    &target,
                    &partial,
                    &failed,
                    &m.keys().cloned().collect::<Vec<_>>(),
                );
            }
        }
        Ok(())
    };
    let no_changes = incremental
        && !(refresh_js && ast_incomplete)
        && code.is_empty()
        && semantic.is_empty()
        && ar(&detection["deleted_files"]).is_empty()
        && ar(&detection["excluded_files"]).is_empty()
        && ar(&pg["nodes"]).is_empty()
        && ar(&pg["edges"]).is_empty()
        && ar(&cargo["nodes"]).is_empty()
        && ar(&cargo["edges"]).is_empty();
    if a.flag("no-cluster") {
        if no_changes {
            if !prune.is_empty() {
                state::prune_sources(&graph_path, &prune)?;
            }
            out.line("[graphicle extract] no incremental changes detected (--no-cluster); outputs left untouched.");
        } else {
            with_json_edges(&mut merged, ast_records);
            if merge_existing {
                build::merge_raw_extraction(&mut merged, &graph_path, &prune, Some(&target), None)?;
                handle_shrink(&merged["_unverified_semantic_shrink"], out)?;
            }
            merged["nodes"] = json!(build::dedupe_nodes(ar(&merged["nodes"]))?);
            merged["edges"] = json!(build::dedupe_edges(ar(&merged["edges"]))?);
            build::disambiguate_file_labels_in_nodes(merged["nodes"].as_array_mut().unwrap());
            // C# methods display with their owning type, as in the build
            // (Graphify 0.9.98, #4883).
            let edges = std::mem::take(&mut merged["edges"]);
            build::qualify_csharp_method_labels_in_nodes(
                merged["nodes"].as_array_mut().unwrap(),
                ar(&edges),
            );
            merged["edges"] = edges;
            // The endpoint rules of the clustered build (#2873): an import of an
            // external module gets a typed stub node, and any other edge
            // without two declared endpoints is dropped instead of shipping a
            // phantom (Graphify 0.9.80, #4189).
            let dropped = build::finalize_raw_graph_endpoints(&mut merged);
            if dropped > 0 {
                d.stderr.push(build::schema_invalid_edges_warning(dropped));
            }
            let source = ar(&merged["nodes"])
                .iter()
                .map(|n| (n["id"].to_string(), n["source_file"].clone()))
                .collect::<std::collections::BTreeMap<_, _>>();
            for e in merged["edges"].as_array_mut().unwrap() {
                if !build::truthy(&e["source_file"]) {
                    e["source_file"] = source
                        .get(&e["source"].to_string())
                        .filter(|v| build::truthy(v))
                        .or_else(|| source.get(&e["target"].to_string()))
                        .cloned()
                        .unwrap_or(json!(""));
                }
            }
            if incomplete
                && !allow_partial
                && matches!(
                    crate::export::existing_graph_node_count(&graph_path),
                    crate::export::ExistingGraph::Malformed
                )
            {
                return Err("extraction was incomplete and existing graph is corrupt; refusing to overwrite".into());
            }
            if incomplete
                && !allow_partial
                && let crate::export::ExistingGraph::Count(old) =
                    crate::export::existing_graph_node_count(&graph_path)
                && ar(&merged["nodes"]).len() < old
            {
                return Err("extraction was incomplete and graph shrank; refusing to overwrite a complete graph with a partial one".into());
            }
            crate::export::backup_if_protected(&dir, &mut d);
            // merge_raw_extraction has consumed the run-only keys; graph.json
            // must not carry this run's absolute input paths (#4189).
            state::write_json_compact(
                &graph_path,
                &state::Without(&merged, &extract::RUN_ONLY_EXTRACTION_KEYS),
            )
            .map_err(crate::Error::from)?;
            out.line(format!(
                "[graphicle extract] wrote {} — {} nodes, {} edges (no clustering)",
                graph_path.display(),
                ar(&merged["nodes"]).len(),
                ar(&merged["edges"]).len()
            ));
        }
    } else {
        let options = build::BuildOptions {
            dedup: !a.flag("no-dedup"),
            dedup_llm_backend: a.flag("dedup-llm").then(|| backend.clone()).flatten(),
            root: Some(target.clone()),
            ..Default::default()
        };
        // Only the token counters of `merged` are read after the build, so the
        // build takes the extraction itself instead of two copies of it.
        let counters = json!({"input_tokens": merged["input_tokens"], "output_tokens": merged["output_tokens"]});
        let mut extraction = std::mem::replace(&mut merged, counters);
        let mut g = if merge_existing {
            with_json_edges(&mut extraction, ast_records);
            build::build_merge_owned(
                vec![extraction],
                &build::MergeOptions {
                    graph_path: Some(graph_path.clone()),
                    prune_sources: prune,
                    root: Some(target.clone()),
                    dedup: options.dedup,
                    dedup_llm_backend: options.dedup_llm_backend.clone(),
                    ..Default::default()
                },
                &mut d,
                Some(&mut runtime),
            )?
        } else {
            // The AST edge records move into the graph with no JSON copy.
            build::build_owned_records(
                extraction,
                ast_records,
                &options,
                &mut d,
                Some(&mut runtime),
            )?
        };
        handle_shrink(
            g.attributes
                .get("_unverified_semantic_shrink")
                .unwrap_or(&Value::Null),
            out,
        )?;
        if g.nodes.is_empty() {
            return Err("graph is empty — extraction produced no nodes".into());
        }
        // The extraction's records are now graph attributes and are freed: hand
        // their pages back before clustering allocates (`par::trim`).
        crate::par::trim();
        stages.mark("build", &mut d.stderr);
        let comm = crate::cluster::cluster(&g, resolution, exclude_hubs, "auto")?;
        stages.mark("cluster", &mut d.stderr);
        crate::export::backup_if_protected(&dir, &mut d);
        // A complete run force-writes, so to_json's node-count guard never sees
        // a graph dedup made smaller: refuse that unless the user accepts it,
        // excusing only this run's deletions (#3774). --allow-partial does not
        // accept that shrink.
        let (dedup_collapsed, pruned_nodes) = build::take_shrink_accounting(&mut g);
        if !incomplete
            && options.dedup
            && !allow_dedup_shrink
            && dedup_collapsed > 0
            && let crate::export::ExistingGraph::Count(old) =
                crate::export::existing_graph_node_count(&graph_path)
            && (g.nodes.len() as u64) < (old as u64).saturating_sub(pruned_nodes)
        {
            out.diagnostics(d);
            out.warn(format!(
                "[graphicle extract] error: dedup merged {dedup_collapsed} node(s); writing would shrink the graph from {old} nodes to {} nodes. Refusing to overwrite {}. Pass --allow-dedup-shrink to write the smaller graph.",
                g.nodes.len(),
                graph_path.display()
            ));
            out.exit_code = 1;
            return Ok(());
        }
        let profiled = crate::profile::span("write.graph_json");
        if !crate::export::to_json(
            &g,
            &comm,
            &graph_path,
            &crate::export::JsonOptions {
                force: allow_partial || !incomplete,
                built_at_commit: crate::export::git_head(Some(&target)),
                ..Default::default()
            },
            &mut d,
        )? {
            out.diagnostics(d);
            return Err("extraction was incomplete; refusing to overwrite a complete graph with a smaller partial result".into());
        }
        drop(profiled);
        let profiled = crate::profile::span("write.analysis");
        // The analyses only read the graph; they run side by side.
        let (cohesion, gods, surprises) = std::thread::scope(|scope| {
            let cohesion = scope.spawn(|| crate::cluster::score_all(&g, &comm));
            let gods = scope.spawn(|| crate::analyze::god_nodes(&g, 10, exclude_hubs));
            let surprises =
                crate::analyze::surprising_connections(&g, &comm, crate::analyze::SURPRISES_TOP_N);
            let join = |h: std::thread::ScopedJoinHandle<'_, Value>| {
                h.join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            };
            let gods = gods
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            (join(cohesion), gods, surprises)
        });
        let analysis = json!({"communities":crate::cluster::communities_to_json(&comm),"cohesion":cohesion,"gods":gods.unwrap_or_default(),"surprises":surprises.unwrap_or_default(),"tokens":{"input":merged["input_tokens"],"output":merged["output_tokens"]}});
        paths::write_output_json(
            &dir.join(".graphicle_analysis.json"),
            &analysis,
            Some(2),
            true,
        )
        .map_err(crate::Error::from)?;
        drop(profiled);
        if tokens(&merged, "output_tokens") > 0 {
            paths::write_output_json(
                &dir.join(".graphicle_semantic_marker"),
                &json!({"output_tokens":merged["output_tokens"]}),
                None,
                true,
            )
            .map_err(crate::Error::from)?;
        }
        out.line(format!(
            "[graphicle extract] wrote {}: {} nodes, {} edges, {} communities",
            graph_path.display(),
            g.nodes.len(),
            g.edge_count(),
            comm.len()
        ));
        crate::par::drop_later((g, comm));
    }
    // A flagless extract that ingested documents changes the scope back to
    // a full graph (Graphify 0.9.101, #4923).
    if !code_only && !semantic.is_empty() && !dry_run_only {
        crate::watch::set_flag_config(&dir, "code_only", false);
    }
    // Not through a symbolic link the repository shipped at this name.
    crate::fsutil::write_no_follow(
        &dir.join(".graphicle_root"),
        target.to_string_lossy().as_bytes(),
    )
    .map_err(crate::Error::from)?;
    // Retrying only a failed callee would not repair the edges of its
    // unchanged callers: an incomplete refresh keeps the previous resolver
    // snapshot, so the next run refreshes again, even for a deleted input.
    let hold_manifest = refresh_js && (ast_incomplete || !failed.is_empty());
    let resolution_inputs = strings(&detection["resolution_inputs"]);
    if has_path && !hold_manifest {
        manifest
            .as_object_mut()
            .unwrap()
            .insert("resolution_inputs".into(), json!(resolution_inputs));
        let stamped = manifest
            .as_object()
            .unwrap()
            .values()
            .flat_map(strings)
            .collect::<BTreeSet<_>>();
        let clear = semantic_paths
            .iter()
            .filter(|s| !stamped.contains(*s))
            .cloned()
            .collect();
        let _profiled = crate::profile::span("write.manifest");
        detect::save_manifest(
            manifest.as_object().unwrap(),
            &manifest_path,
            "both",
            &detect::ManifestOptions {
                root: Some(target.clone()),
                scan_corpus: Some(
                    files
                        .as_object()
                        .into_iter()
                        .flatten()
                        .flat_map(|(_, v)| strings(v))
                        .chain(resolution_inputs.iter().cloned())
                        .collect(),
                ),
                clear_semantic: Some(clear),
                clear_ast: Some(failed),
                ast_empty: (!skipped.is_empty()).then_some(skipped),
                // A no-op `--no-cluster` run keeps the stamps it has
                // (Graphify 0.9.122, #5531).
                keep_stamps: a.flag("no-cluster") && no_changes,
                ..Default::default()
            },
        )?;
    } else if !has_path {
        let _ = fs::remove_file(manifest_path);
    }
    if !incomplete {
        let _ = fs::remove_file(dir.join("needs_update"));
    }
    if a.flag("global") {
        let mut store = crate::global_graph::GlobalStore::default_location()?;
        let tag = a.get("as").unwrap_or_else(|| {
            target
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("project")
        });
        match store.add(&graph_path, tag) {
            Ok(v) => out.line(format!("[graphicle global] {v}")),
            Err(e) => out.warn(format!("could not merge global graph: {e}")),
        }
    }
    if hits > 0 {
        out.line(format!(
            "[graphicle extract] semantic cache: {hits} cached, {} re-extracted",
            semantic.len() - hits
        ));
    }
    if tokens(&merged, "input_tokens") != 0 || tokens(&merged, "output_tokens") != 0 {
        out.line(format!(
            "tokens: {} in / {} out; estimated cost ${:.4}",
            merged["input_tokens"],
            merged["output_tokens"],
            runtime.config.estimate_cost(
                backend.as_deref().unwrap_or(""),
                tokens(&merged, "input_tokens") as f64,
                tokens(&merged, "output_tokens") as f64
            )
        ));
        record_extract_cost(
            &dir,
            tokens(&merged, "input_tokens"),
            tokens(&merged, "output_tokens"),
            total_files,
            &mut d.stderr,
        );
    }
    stages.mark("write", &mut d.stderr);
    stages.total(&mut d.stderr);
    out.diagnostics(d);
    Ok(())
}
#[cfg(test)]
mod tests {
    use serde_json::json;

    /// Graphify 0.9.96 (#1769): each run is added to cost.json; an existing
    /// ledger is kept and an unreadable one is not overwritten.
    #[test]
    fn extract_runs_are_added_to_the_cost_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let cost_path = dir.path().join("cost.json");
        let mut stderr = vec![];
        super::record_extract_cost(dir.path(), 100, 40, 2, &mut stderr);
        super::record_extract_cost(dir.path(), 100, 40, 2, &mut stderr);
        let cost: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cost_path).unwrap()).unwrap();
        assert_eq!(cost["runs"].as_array().unwrap().len(), 2);
        assert_eq!(cost["runs"][0]["files"], 2);
        assert!(
            cost["runs"][0]["date"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
        assert_eq!(
            (
                cost["total_input_tokens"].clone(),
                cost["total_output_tokens"].clone()
            ),
            (json!(200), json!(80))
        );
        let earlier = json!({"date": "2026-01-01T00:00:00+00:00", "input_tokens": 5000, "output_tokens": 0, "files": 493});
        std::fs::write(
            &cost_path,
            json!({"runs": [earlier], "total_input_tokens": 5000, "total_output_tokens": 0})
                .to_string(),
        )
        .unwrap();
        super::record_extract_cost(dir.path(), 100, 40, 2, &mut stderr);
        let cost: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cost_path).unwrap()).unwrap();
        assert_eq!(cost["runs"][0], earlier);
        assert_eq!(cost["total_input_tokens"], 5100);
        assert!(stderr.is_empty(), "{stderr:?}");
        for bad in [
            "{not json",
            "[]",
            "null",
            "{\"runs\": {}}",
            "{\"runs\": [], \"total_input_tokens\": \"5\"}",
            "{\"runs\": [], \"total_input_tokens\": null}",
        ] {
            std::fs::write(&cost_path, bad).unwrap();
            super::record_extract_cost(dir.path(), 100, 40, 2, &mut stderr);
            assert_eq!(std::fs::read_to_string(&cost_path).unwrap(), bad);
        }
    }

    /// Graphify 0.9.85 (#4101): only a run with omitted files and no
    /// truncated or hollow chunk gets the coverage note.
    #[test]
    fn incomplete_warning_names_a_coverage_gap_only_without_truncation() {
        let gap = super::incomplete_semantic_warning(2, 0);
        assert!(gap.starts_with("[graphicle extract] semantic extraction is incomplete: 2 dispatched file(s) produced no nodes and 0 came back truncated or hollow. None of this run's chunks came back truncated"), "{gap}");
        assert!(gap.contains("try a smaller --token-budget"), "{gap}");
        assert!(gap.ends_with("The shrink guard stays armed for this write; pass --allow-partial to overwrite a larger existing graph anyway."), "{gap}");
        for (omitted, truncated) in [(2, 1), (0, 1)] {
            let text = super::incomplete_semantic_warning(omitted, truncated);
            assert!(!text.contains("None of this run's chunks"), "{text}");
            assert!(text.contains(&format!("{omitted} dispatched file(s) produced no nodes and {truncated} came back truncated or hollow. The shrink guard")), "{text}");
        }
    }

    /// Graphify 0.9.81/0.9.87/0.9.88: unchanged nodes keep the resolver
    /// markers that cannot be rebuilt from labels.
    #[test]
    fn resolution_context_keeps_the_newer_markers() {
        let root = tempfile::tempdir().unwrap();
        let existing = json!({"nodes": [{
            "id": "m_f", "label": "f()", "source_file": "m.py", "file_type": "code", "type": "function",
            "source_location": "L1", "_origin": "ast",
            "_ts_public_twin": "m_g", "_py_property": true, "_java_ret": "Widget", "_callable": true,
            "metadata": {"python_opaque_bases": ["Base"], "other": 1},
        }], "links": []});
        let files = json!({"code": ["m.py"]});
        let (nodes, _) = super::context(&existing, root.path(), &files, &[]);
        assert_eq!(nodes.len(), 1, "{nodes:?}");
        let node = &nodes[0];
        for key in ["_ts_public_twin", "_py_property", "_java_ret", "_callable"] {
            assert_eq!(node[key], existing["nodes"][0][key], "{key}");
        }
        assert_eq!(node["metadata"], json!({"python_opaque_bases": ["Base"]}));
    }
    /// Graphify 0.9.96 (#4726), 0.9.99, 0.9.101 and 0.9.102: the Python
    /// return-type, Go field, C++ qualified-owner and Go package-path markers
    /// survive, and a `references` edge with context `return_type` comes
    /// along with its context while other `references` edges stay out.
    #[test]
    fn resolution_context_keeps_the_0_9_102_markers_and_return_types() {
        let root = tempfile::tempdir().unwrap();
        let existing = json!({"nodes": [
            {"id": "m_f", "label": "f()", "source_file": "m.py", "file_type": "code",
             "type": "function", "source_location": "L1", "_origin": "ast",
             "_py_return_type": "Widget", "_py_fixture": "function",
             "_go_fields": {"db": "DB"}, "_cpp_qualified": "ns::Widget::f",
             "_go_package_path": "example.com/m"},
            {"id": "m_widget", "label": "Widget", "source_file": "m.py", "file_type": "code",
             "type": "class", "source_location": "L5", "_origin": "ast"},
        ], "links": [
            {"source": "m_f", "target": "m_widget", "relation": "references",
             "context": "return_type", "source_file": "m.py", "_origin": "ast"},
            {"source": "m_f", "target": "m_widget", "relation": "references",
             "context": "parameter_type", "source_file": "m.py", "_origin": "ast"},
        ]});
        let files = json!({"code": ["m.py"]});
        let (nodes, edges) = super::context(&existing, root.path(), &files, &[]);
        let node = nodes.iter().find(|n| n["id"] == "m_f").unwrap();
        for key in [
            "_py_return_type",
            "_py_fixture",
            "_go_fields",
            "_cpp_qualified",
            "_go_package_path",
        ] {
            assert_eq!(node[key], existing["nodes"][0][key], "{key}");
        }
        assert_eq!(edges.len(), 1, "{edges:?}");
        assert_eq!(edges[0]["relation"], "references");
        assert_eq!(edges[0]["context"], "return_type");
    }
}
