// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/llm.py
//! Adaptive retry, deterministic corpus merging and incremental checkpoints.
use crate::{
    build::Diagnostics,
    cache::{ExtractionCache, Prompt, SemanticOptions},
    file_slice::{Unit, unit_path},
    llm::{self, Error, ErrorKind, Result, Runtime},
    llm_config as cfg, llm_parse as parse,
    python_compat::{scalar_key, string},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Instant,
};
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtractOptions {
    pub backend: Option<String>,
    pub model: Option<String>,
    pub root: PathBuf,
    pub deep_mode: bool,
    #[serde(skip_serializing)]
    pub api_key: Option<String>,
}
impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            backend: None,
            model: None,
            root: PathBuf::from("."),
            deep_mode: false,
            api_key: None,
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CorpusOptions {
    #[serde(flatten)]
    pub extract: ExtractOptions,
    pub token_budget: Option<i64>,
    pub chunk_size: i64,
    pub max_concurrency: i64,
    pub max_retry_depth: Option<i64>,
    pub cache_root: Option<PathBuf>,
    pub use_tokenizer: bool,
}
impl Default for CorpusOptions {
    fn default() -> Self {
        Self {
            extract: ExtractOptions {
                backend: Some("kimi".into()),
                ..Default::default()
            },
            token_budget: Some(60_000),
            chunk_size: 20,
            max_concurrency: 4,
            max_retry_depth: None,
            cache_root: None,
            use_tokenizer: true,
        }
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct Progress {
    pub index: usize,
    pub total: usize,
    pub result: Value,
}
pub(crate) type Extractor<'a> =
    dyn Fn(&[Unit], &ExtractOptions, &mut Diagnostics) -> Result<Value> + Sync + 'a;
impl Runtime {
    pub fn adaptive(
        &self,
        chunk: &[Unit],
        o: &ExtractOptions,
        max_depth: i64,
        depth: i64,
        d: &mut Diagnostics,
    ) -> Result<Value> {
        self.adaptive_using(chunk, o, max_depth, depth, d, &|c, o, d| {
            self.extract_files(c, o, d)
        })
    }
    pub(crate) fn adaptive_using(
        &self,
        chunk: &[Unit],
        o: &ExtractOptions,
        max_depth: i64,
        depth: i64,
        d: &mut Diagnostics,
        call: &Extractor<'_>,
    ) -> Result<Value> {
        if chunk.is_empty() {
            return Err(Error::value("Cannot retry an empty chunk"));
        }
        let max_depth = max_depth.clamp(0, 8);
        let split_slice = || -> Option<(Vec<Unit>, Vec<Unit>)> {
            if chunk.len() != 1 || depth >= max_depth {
                return None;
            }
            let mut source = self.source.lock().ok()?;
            let full;
            let s = match &chunk[0] {
                Unit::Slice(s) => s,
                // A splittable text file below the character cap is bisected
                // as a full-range slice too (Graphify 0.9.105, #5072).
                Unit::Path(path) if crate::file_slice::is_splittable_text(path) => {
                    let n = source.source.unit_source_text(path).ok()?.chars().count();
                    full = crate::file_slice::FileSlice::new(path.clone(), 0, n as i64, 0, 1);
                    &full
                }
                _ => return None,
            };
            source
                .source
                .bisect_slice(s)
                .map(|(a, b)| (vec![Unit::Slice(a)], vec![Unit::Slice(b)]))
        };
        let merge_two =
            |left: &[Unit], right: &[Unit], model: Value, d: &mut Diagnostics| -> Result<Value> {
                let left = self.adaptive_using(left, o, max_depth, depth + 1, d, call)?;
                let right = self.adaptive_using(right, o, max_depth, depth + 1, d, call)?;
                let mut v = parse::empty();
                parse::merge_into(&mut v, &left);
                parse::merge_into(&mut v, &right);
                v["model"] = model;
                v["finish_reason"] = json!("stop");
                v["_partial_files"] = json!(parse::merged_partial_files(&[&left, &right]));
                Ok(v)
            };
        let mut result = call(chunk, o, d);
        if max_depth > 0 {
            for delay in [2.0, 8.0] {
                if !result
                    .as_ref()
                    .is_ok_and(|r| r["finish_reason"].as_str() == Some("hollow"))
                {
                    break;
                }
                d.stderr.push(format!(
                    "[graphicle] retrying the same chunk of {} in {delay}s after a hollow response",
                    chunk.len()
                ));
                self.sleep(delay);
                result = call(chunk, o, d);
            }
        }
        let mut result = match result {
            Ok(v) => v,
            Err(e) => {
                let timed = e.kind == ErrorKind::Timeout;
                if !timed && !llm::context_exceeded(&e.message) {
                    return Err(e);
                }
                let reason = if timed {
                    "timed out"
                } else {
                    "exceeded context"
                };
                if chunk.len() == 1 {
                    if let Some((left, right)) = split_slice() {
                        d.stderr.push(format!("[graphicle] slice of {} {reason} at depth {depth}; splitting the slice and retrying",unit_path(&chunk[0]).display()));
                        return merge_two(&left, &right, json!(o.model), d);
                    }
                    d.stderr.push(format!(
                        "[graphicle] single-file chunk {} {} and cannot be split further: {e}",
                        unit_path(&chunk[0]).display(),
                        if timed {
                            "timed out"
                        } else {
                            "exceeds model context"
                        }
                    ));
                    // The chunk's files are partial, as on the hollow give-up
                    // path, so a parent whose other slices succeeded is not
                    // cached as complete (Graphify 0.9.107, #5099).
                    let mut empty = empty_result(o);
                    mark_chunk_partial(&mut empty, chunk);
                    return Ok(empty);
                }
                if depth >= max_depth {
                    d.stderr.push(format!("[graphicle] chunk of {} {} at recursion depth {depth} (max {max_depth}) — dropping",chunk.len(),if timed{"still times out"}else{"still overflows context"}));
                    let mut empty = empty_result(o);
                    mark_chunk_partial(&mut empty, chunk);
                    return Ok(empty);
                }
                d.stderr.push(format!("[graphicle] chunk of {} {reason} at depth {depth} ({:?}); splitting in half and retrying",chunk.len(),e.kind));
                let mid = chunk.len() / 2;
                return merge_two(&chunk[..mid], &chunk[mid..], json!(o.model), d);
            }
        };
        if result["finish_reason"].as_str() == Some("hollow") {
            d.stderr.push(format!("[graphicle] chunk of {} still hollow after {} attempt(s) — giving up on this chunk. Its files are marked for re-extraction on the next run. A hollow response usually means a rate limit, a transport hiccup, a refusal, or a model that answered in prose rather than JSON.",chunk.len(),if max_depth>0{3}else{1}));
            mark_chunk_partial(&mut result, chunk);
            result["finish_reason"] = json!("stop");
            return Ok(result);
        }
        if result["finish_reason"].as_str() != Some("length") {
            return Ok(result);
        }
        if chunk.len() == 1 {
            if let Some((left, right)) = split_slice() {
                d.stderr.push(format!("[graphicle] slice of {} truncated at depth {depth}; splitting the slice and retrying",unit_path(&chunk[0]).display()));
                return merge_two(&left, &right, json!(o.model), d);
            }
            d.stderr.push(format!("[graphicle] single-file chunk {} truncated at max_completion_tokens — partial result kept (not cached as complete)",unit_path(&chunk[0]).display()));
            mark_chunk_partial(&mut result, chunk);
            return Ok(result);
        }
        if depth >= max_depth {
            d.stderr.push(format!("[graphicle] chunk of {} still truncated at recursion depth {depth} (max {max_depth}) — partial result kept (not cached as complete)",chunk.len()));
            mark_chunk_partial(&mut result, chunk);
            return Ok(result);
        }
        let mid = chunk.len() / 2;
        d.stderr.push(format!("[graphicle] chunk of {} truncated at depth {depth}, splitting into halves of {mid} and {}",chunk.len(),chunk.len()-mid));
        merge_two(&chunk[..mid], &chunk[mid..], result["model"].clone(), d)
    }
    pub fn extract_corpus(
        &self,
        files: &[Unit],
        o: &CorpusOptions,
        cache: &mut ExtractionCache,
        d: &mut Diagnostics,
        on_done: &mut dyn FnMut(Progress),
    ) -> Result<Value> {
        self.corpus_using(files, o, cache, d, on_done, &|c, o, d| {
            self.extract_files(c, o, d)
        })
    }
    pub(crate) fn corpus_using(
        &self,
        files: &[Unit],
        o: &CorpusOptions,
        cache: &mut ExtractionCache,
        d: &mut Diagnostics,
        on_done: &mut dyn FnMut(Progress),
        call: &Extractor<'_>,
    ) -> Result<Value> {
        let chunks = {
            let mut source = self
                .source
                .lock()
                .map_err(|_| Error::runtime("source cache lock poisoned"))?;
            let files = source.expand(files).map_err(Error::value)?;
            if let Some(b) = o.token_budget {
                source
                    .pack(&files, b, o.use_tokenizer)
                    .map_err(Error::value)?
            } else {
                if o.chunk_size == 0 {
                    return Err(Error::value("range() arg 3 must not be zero"));
                }
                if o.chunk_size < 0 {
                    vec![]
                } else {
                    files
                        .chunks(o.chunk_size as usize)
                        .map(|s| s.to_vec())
                        .collect()
                }
            }
        };
        let total = chunks.len();
        let workers = self.worker_count(
            o.extract.backend.as_deref().unwrap_or("kimi"),
            o.max_concurrency,
            total,
        );
        let max_depth = o
            .max_retry_depth
            .unwrap_or_else(|| cfg::max_retry_depth(&self.config.env, 3))
            .clamp(0, 8);
        let mut merged = json!({"nodes":[],"edges":[],"hyperedges":[],"input_tokens":0,"output_tokens":0,"failed_chunks":0});
        let mut results: BTreeMap<usize, Arc<Value>> = BTreeMap::new();
        // Graphify 0.9.96 (#3616): the chunks that raised before returning a
        // response, so reconcile does not call their files model omissions.
        let mut failed = BTreeSet::new();
        // A file split into slices is complete only once every slice has
        // returned (Graphify 0.9.101, #4943): its results are held until the
        // last slice succeeds and then saved in one write, in chunk order.
        let mut slices_left: BTreeMap<PathBuf, usize> = BTreeMap::new();
        for unit in chunks.iter().flatten() {
            if matches!(unit, Unit::Slice(_)) {
                *slices_left
                    .entry(unit_path(unit).to_path_buf())
                    .or_default() += 1;
            }
        }
        // Precomputed slices that do not cover their whole file must never be
        // saved or cached as a complete extraction of it (Graphify 0.9.106,
        // #5106).
        let incomplete_parents: BTreeSet<PathBuf> = {
            let mut by_parent: BTreeMap<PathBuf, Vec<&crate::file_slice::FileSlice>> =
                BTreeMap::new();
            let mut whole: BTreeSet<PathBuf> = BTreeSet::new();
            for unit in chunks.iter().flatten() {
                match unit {
                    Unit::Slice(s) => by_parent
                        .entry(unit_path(unit).to_path_buf())
                        .or_default()
                        .push(s),
                    Unit::Path(p) => {
                        whole.insert(p.clone());
                    }
                }
            }
            let mut source = self
                .source
                .lock()
                .map_err(|_| Error::runtime("source cache lock poisoned"))?;
            by_parent
                .into_iter()
                .filter(|(p, _)| !whole.contains(p))
                .filter(|(p, slices)| {
                    let total = source
                        .source
                        .unit_source_text(p)
                        .map(|t| t.chars().count() as i64)
                        .ok();
                    !crate::file_slice::is_complete_slice_coverage(slices, total)
                })
                .map(|(p, _)| p)
                .collect()
        };
        let mut held: BTreeMap<PathBuf, Vec<(usize, Arc<Value>)>> = BTreeMap::new();
        let run = |index: usize| {
            let mut d = Diagnostics::default();
            let start = Instant::now();
            let mut result =
                self.adaptive_using(&chunks[index], &o.extract, max_depth, 0, &mut d, call);
            if let Ok(v) = &mut result {
                v["elapsed_seconds"] =
                    json!((start.elapsed().as_secs_f64() * 100.0).round() / 100.0)
            }
            (index, result, d)
        };
        let mut accept = |(index, result, mut logs): (usize, Result<Value>, Diagnostics)| {
            d.stdout.append(&mut logs.stdout);
            d.stderr.append(&mut logs.stderr);
            match result {
                Ok(result) => {
                    let shared = Arc::new(result);
                    if workers == 1 {
                        parse::merge_into(&mut merged, &shared)
                    }
                    if cfg::get(&self.config.env, "GRAPHICLE_NO_INCREMENTAL_CACHE").is_empty() {
                        let chunk = &chunks[index];
                        let whole: Vec<Unit> = chunk
                            .iter()
                            .filter(|u| !matches!(u, Unit::Slice(_)))
                            .cloned()
                            .collect();
                        if !whole.is_empty() {
                            checkpoint(&shared, &whole, o, cache, d)
                        }
                        let mut parents: Vec<PathBuf> = Vec::new();
                        for unit in chunk.iter().filter(|u| matches!(u, Unit::Slice(_))) {
                            let parent = unit_path(unit).to_path_buf();
                            if let Some(left) = slices_left.get_mut(&parent) {
                                *left = left.saturating_sub(1);
                            }
                            if !parents.contains(&parent) {
                                parents.push(parent);
                            }
                        }
                        for parent in parents {
                            held.entry(parent.clone())
                                .or_default()
                                .push((index, Arc::clone(&shared)));
                            if slices_left.get(&parent) == Some(&0) {
                                let mut parts = held.remove(&parent).unwrap_or_default();
                                // Incomplete coverage stays unsaved (#5106).
                                if incomplete_parents.contains(&parent) {
                                    continue;
                                }
                                parts.sort_by_key(|(i, _)| *i);
                                let mut combined = json!({});
                                for bucket in ["nodes", "edges", "hyperedges"] {
                                    combined[bucket] = Value::Array(
                                        parts
                                            .iter()
                                            .flat_map(|(_, r)| {
                                                r[bucket].as_array().cloned().unwrap_or_default()
                                            })
                                            .collect(),
                                    );
                                }
                                let refs: Vec<&Value> =
                                    parts.iter().map(|(_, r)| r.as_ref()).collect();
                                combined["_partial_files"] =
                                    json!(parse::merged_partial_files(&refs));
                                checkpoint(&combined, &[Unit::Path(parent)], o, cache, d)
                            }
                        }
                    }
                    on_done(Progress {
                        index,
                        total,
                        result: (*shared).clone(),
                    });
                    if workers > 1 {
                        results.insert(index, shared);
                    }
                }
                Err(e) => {
                    d.stderr.push(format!(
                        "[graphicle] chunk {}/{total} failed: {e}",
                        index + 1
                    ));
                    let n = merged["failed_chunks"].as_u64().unwrap_or(0) + 1;
                    merged["failed_chunks"] = json!(n);
                    failed.insert(index);
                }
            }
        };
        if workers == 1 {
            for i in 0..total {
                accept(run(i))
            }
        } else {
            let next = AtomicUsize::new(0);
            let (sender, receiver) = mpsc::channel();
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    let sender = sender.clone();
                    let run = &run;
                    let next = &next;
                    scope.spawn(move || {
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            if i >= total {
                                break;
                            }
                            if sender.send(run(i)).is_err() {
                                break;
                            }
                        }
                    });
                }
                drop(sender);
                for result in receiver {
                    // A failing progress callback stops the chunks not yet
                    // started; those in flight finish and the failure goes
                    // on unchanged (Graphify 0.9.109, #5184).
                    if let Err(panic) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| accept(result)))
                    {
                        next.store(total, Ordering::Relaxed);
                        std::panic::resume_unwind(panic);
                    }
                }
            });
        }
        for result in results.values() {
            parse::merge_into(&mut merged, result)
        }
        if merged["failed_chunks"].as_u64().unwrap_or(0) > 0 {
            d.stderr.push(format!("[graphicle] WARNING: {}/{total} semantic chunk(s) failed — see errors above. Partial results returned.",merged["failed_chunks"]))
        }
        // A failed slice leaves its parent with nodes from the other slices,
        // so the parent looks covered: it is named partial so the final save
        // stamps it and the next run retries it (#4943).
        let mut failed_parents: BTreeSet<String> = failed
            .iter()
            .filter_map(|&i| chunks.get(i))
            .flatten()
            .filter(|u| matches!(u, Unit::Slice(_)))
            .map(|u| unit_path(u).to_string_lossy().into_owned())
            .collect();
        // Incomplete precomputed coverage is partial too (#5106).
        failed_parents.extend(
            incomplete_parents
                .iter()
                .map(|p| p.to_string_lossy().into_owned()),
        );
        if !failed_parents.is_empty() {
            let mut partial: BTreeSet<String> = merged["_partial_files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            partial.extend(failed_parents);
            merged["_partial_files"] = json!(partial);
        }
        reconcile_failed(&mut merged, &chunks, &o.extract.root, &failed, d);
        llm::stamp_semantic_origin(&mut merged);
        llm::downgrade_non_ast_extracted_confidence(&mut merged);
        Ok(merged)
    }
}
fn empty_result(o: &ExtractOptions) -> Value {
    json!({"nodes":[],"edges":[],"hyperedges":[],"input_tokens":0,"output_tokens":0,"model":o.model,"finish_reason":"stop"})
}
fn mark_chunk_partial(v: &mut Value, chunk: &[Unit]) {
    parse::mark_partial(v);
    let mut files: BTreeSet<_> = parse::merged_partial_files(&[v]).into_iter().collect();
    files.extend(parse::chunk_partial_files(chunk));
    v["_partial_files"] = json!(files);
}
fn checkpoint(
    result: &Value,
    chunk: &[Unit],
    o: &CorpusOptions,
    cache: &mut ExtractionCache,
    d: &mut Diagnostics,
) {
    let warnings_before = cache.warnings.len();
    let partial = parse::partial_source_files(result);
    let options = SemanticOptions {
        root: o.extract.root.clone(),
        cache_root: o.cache_root.clone(),
        mode: o.extract.deep_mode.then(|| "deep".into()),
        prompt: Some(Prompt::Text(llm::extraction_system(o.extract.deep_mode))),
        prompt_file: None,
        merge_existing: true,
        allowed_source_files: Some(
            chunk
                .iter()
                .map(|u| unit_path(u).to_string_lossy().into_owned())
                .collect(),
        ),
        partial_source_files: (!partial.is_empty()).then_some(partial),
    };
    if let Err(e) = cache.save_semantic(
        result["nodes"].as_array().map(Vec::as_slice).unwrap_or(&[]),
        result["edges"].as_array().map(Vec::as_slice).unwrap_or(&[]),
        result["hyperedges"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]),
        &options,
    ) {
        d.stderr.push(format!(
            "[graphicle] incremental cache checkpoint failed: {e}"
        ))
    }
    d.stderr
        .extend(cache.warnings[warnings_before..].iter().cloned());
}
pub fn reconcile(merged: &mut Value, chunks: &[Vec<Unit>], root: &Path, d: &mut Diagnostics) {
    reconcile_failed(merged, chunks, root, &BTreeSet::new(), d)
}
/// `reconcile` where `failed` names the chunks that raised: their files never
/// got a response, so they are warned about apart from the files the model
/// omitted (Graphify 0.9.96, #3616). `uncovered_files` lists both.
pub fn reconcile_failed(
    merged: &mut Value,
    chunks: &[Vec<Unit>],
    root: &Path,
    failed: &BTreeSet<usize>,
    d: &mut Diagnostics,
) {
    let failed_files: HashSet<PathBuf> = failed
        .iter()
        .filter_map(|&i| chunks.get(i))
        .flatten()
        .map(|u| unit_path(u).to_owned())
        .collect();
    let dispatched: BTreeSet<PathBuf> = chunks
        .iter()
        .flatten()
        .map(|u| unit_path(u).to_owned())
        .collect();
    let share_home = crate::fsutil::share_home(root);
    let home = crate::stored_paths::Home::of(root);
    let safe_resolved = |sf: &str| -> Option<PathBuf> {
        let p = Path::new(sf);
        let joined = if p.is_absolute() {
            p.to_owned()
        } else {
            root.join(p)
        };
        if !home.admits(&joined)
            || crate::fsutil::leaves_share(share_home.as_deref(), &joined)
            || !crate::fsutil::may_follow(&joined)
        {
            return None;
        }
        llm::try_resolved_against_root(sf, root).ok()
    };
    let resolved: HashSet<PathBuf> = dispatched
        .iter()
        .filter_map(|p| safe_resolved(&p.to_string_lossy()))
        .collect();
    let out_of_scope = |n: &Value| {
        n["source_file"]
            .as_str()
            .filter(|s| !s.is_empty())
            .is_some_and(|sf| {
                // A file on another machine was not dispatched either; it is
                // not looked at to find out (GHSA-g6c9-j4vm-mwq4).
                !home.admits(Path::new(sf))
                    || safe_resolved(sf).is_some_and(|p| home.is_file(&p) && !resolved.contains(&p))
            })
    };
    let mut ids = BTreeSet::new();
    let mut kept_ids = BTreeSet::new();
    let mut files = BTreeSet::new();
    let mut kept = vec![];
    let mut dropped = 0;
    for n in merged["nodes"].as_array().into_iter().flatten() {
        if out_of_scope(n) {
            dropped += 1;
            if !n["id"].is_null()
                && let Some(k) = scalar_key(&n["id"])
            {
                ids.insert(k);
            }
            files.insert(string(&n["source_file"]));
        } else {
            if !n["id"].is_null()
                && let Some(k) = scalar_key(&n["id"])
            {
                kept_ids.insert(k);
            }
            kept.push(n.clone())
        }
    }
    merged["out_of_scope_dropped"] = json!(dropped);
    if dropped > 0 {
        merged["nodes"] = json!(kept);
        // An edge referencing a dropped node goes. One attributed to an
        // undispatched file stays when both endpoints are kept nodes (#2276);
        // hyperedges stay on the out-of-scope predicate.
        if let Some(edges) = merged["edges"].as_array_mut() {
            edges.retain(|e| {
                let kept_end = |k: &str| scalar_key(&e[k]).is_some_and(|id| kept_ids.contains(&id));
                !["source", "target"]
                    .iter()
                    .any(|k| scalar_key(&e[*k]).is_some_and(|id| ids.contains(&id)))
                    && (!out_of_scope(e) || (kept_end("source") && kept_end("target")))
            })
        }
        if let Some(hs) = merged["hyperedges"].as_array_mut() {
            hs.retain(|h| {
                !out_of_scope(h)
                    && !h["nodes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|v| scalar_key(v).is_some_and(|id| ids.contains(&id)))
            })
        }
        let mut names: Vec<_> = files
            .iter()
            .map(|p| {
                Path::new(p)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        let shown = names.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        let more = if files.len() > 5 {
            format!(" (+{} more)", files.len() - 5)
        } else {
            String::new()
        };
        d.stderr.push(format!("[graphicle] WARNING: dropped {dropped} out-of-scope node(s) attributed to file(s) not dispatched for extraction: {shown}{more}. The model mis-attributed them to another corpus file; they were excluded from the graph (#1895)."));
    }
    // Rationale-stub filter (Graphify 0.9.130, #5884): a chunk's
    // `file_type: "rationale"` node whose id is the model's counter fallback
    // (`<stem>_rationale_<n>`) is prose serialized as a node, which the
    // extraction prompt forbids; it goes with its edges and hyperedges. Only
    // the chunked semantic merge is filtered, never the AST graph, whose
    // rationale nodes share that id shape.
    let stub_ids: BTreeSet<_> = merged["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| llm::is_rationale_stub(n) && !n["id"].is_null())
        .filter_map(|n| scalar_key(&n["id"]))
        .collect();
    merged["rationale_stubs_dropped"] = json!(stub_ids.len());
    if !stub_ids.is_empty() {
        let stub = |v: &Value| scalar_key(v).is_some_and(|id| stub_ids.contains(&id));
        if let Some(nodes) = merged["nodes"].as_array_mut() {
            nodes.retain(|n| !stub(&n["id"]));
        }
        if let Some(edges) = merged["edges"].as_array_mut() {
            edges.retain(|e| !stub(&e["source"]) && !stub(&e["target"]));
        }
        if let Some(hs) = merged["hyperedges"].as_array_mut() {
            hs.retain(|h| !h["nodes"].as_array().into_iter().flatten().any(stub));
        }
        d.stderr.push(format!("[graphicle] WARNING: dropped {} rationale-stub node(s) prose serialized as its own node instead of a `rationale` attribute on the relevant concept node, per the extraction prompt (#751).", stub_ids.len()));
    }
    let covered: HashSet<_> = merged["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["source_file"].as_str().filter(|s| !s.is_empty()))
        .filter_map(safe_resolved)
        .collect();
    let uncovered: Vec<_> = dispatched
        .iter()
        .filter(|p| !crate::fsutil::resolve_missing(p).is_ok_and(|p| covered.contains(&p)))
        .collect();
    merged["uncovered_files"] = json!(
        uncovered
            .iter()
            .map(|p| p.to_string_lossy())
            .collect::<Vec<_>>()
    );
    let (unanswered, omitted): (Vec<&PathBuf>, Vec<&PathBuf>) = uncovered
        .iter()
        .copied()
        .partition(|p| failed_files.contains(*p));
    let names = |files: &[&PathBuf]| {
        let shown = files
            .iter()
            .take(5)
            .map(|p| p.file_name().unwrap_or_default().to_string_lossy())
            .collect::<Vec<_>>()
            .join(", ");
        let more = if files.len() > 5 {
            format!(" (+{} more)", files.len() - 5)
        } else {
            String::new()
        };
        format!("{shown}{more}")
    };
    if !unanswered.is_empty() {
        d.stderr.push(format!("[graphicle] WARNING: {}/{} dispatched file(s) produced no nodes and are absent from the graph: {}. Their chunk failed before returning a response (see errors above); a re-run will retry them.",unanswered.len(),dispatched.len(),names(&unanswered)));
    }
    if !omitted.is_empty() {
        d.stderr.push(format!("[graphicle] WARNING: {}/{} dispatched file(s) produced no nodes and are absent from the graph: {}. The model returned a response but omitted them; a re-run will retry them.",omitted.len(),dispatched.len(),names(&omitted)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Graphify 0.9.96 (#3616): a chunk that raised never got a response, so
    /// its files are not called model omissions; both kinds stay uncovered so
    /// a re-run retries them. Serial and pooled paths alike.
    #[test]
    fn files_of_a_failed_chunk_are_not_reported_as_model_omissions() {
        for workers in [1, 2] {
            let dir = tempfile::tempdir().unwrap();
            for name in ["failed.md", "omitted.md", "kept.md"] {
                std::fs::write(dir.path().join(name), format!("# {name}\n")).unwrap();
            }
            let files: Vec<Unit> = ["failed.md", "omitted.md", "kept.md"]
                .iter()
                .map(|n| Unit::Path(dir.path().join(n)))
                .collect();
            let rt = Runtime::new(crate::llm::Configuration::builtins(
                [("GRAPHICLE_NO_INCREMENTAL_CACHE".into(), "1".into())].into(),
            ));
            let o = CorpusOptions {
                extract: ExtractOptions {
                    backend: Some("kimi".into()),
                    root: dir.path().to_path_buf(),
                    ..Default::default()
                },
                token_budget: None,
                chunk_size: 1,
                max_concurrency: workers,
                ..Default::default()
            };
            let call = |c: &[Unit], _: &ExtractOptions, _: &mut Diagnostics| -> Result<Value> {
                let path = unit_path(&c[0]).to_path_buf();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if name == "failed.md" {
                    return Err(Error::runtime("OpenAI package not installed."));
                }
                let nodes = if name == "omitted.md" {
                    json!([])
                } else {
                    json!([{"id": "k", "source_file": path.to_string_lossy(), "file_type": "document"}])
                };
                Ok(
                    json!({"nodes": nodes, "edges": [], "hyperedges": [], "input_tokens": 1, "output_tokens": 1}),
                )
            };
            let mut d = Diagnostics::default();
            let result = rt
                .corpus_using(
                    &files,
                    &o,
                    &mut ExtractionCache::default(),
                    &mut d,
                    &mut |_| {},
                    &call,
                )
                .unwrap();
            let uncovered: Vec<String> = result["uncovered_files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p.as_str().unwrap().to_string())
                .collect();
            assert_eq!(uncovered.len(), 2, "{uncovered:?}");
            let err = d.stderr.join("\n");
            let failed_line = err
                .lines()
                .find(|l| l.contains("failed.md") && l.contains("produced no nodes"))
                .unwrap_or_default();
            assert!(
                failed_line.contains("Their chunk failed before returning a response"),
                "{err}"
            );
            assert!(!failed_line.contains("omitted them"), "{err}");
            let omitted_line = err
                .lines()
                .find(|l| l.contains("omitted.md") && l.contains("produced no nodes"))
                .unwrap_or_default();
            assert!(
                omitted_line.contains("The model returned a response but omitted them"),
                "{err}"
            );
        }
    }

    /// One corpus pass over `ADR.md` (chunk size 2, one worker) whose every
    /// chunk returns `response`; the merged result and the warnings.
    fn corpus_with(response: Value) -> (Value, String) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ADR.md"), "# adr\n").unwrap();
        let files = vec![Unit::Path(dir.path().join("ADR.md"))];
        let rt = Runtime::new(crate::llm::Configuration::builtins(
            [("GRAPHICLE_NO_INCREMENTAL_CACHE".into(), "1".into())].into(),
        ));
        let o = CorpusOptions {
            extract: ExtractOptions {
                backend: Some("kimi".into()),
                root: dir.path().to_path_buf(),
                ..Default::default()
            },
            token_budget: None,
            chunk_size: 2,
            max_concurrency: 1,
            ..Default::default()
        };
        let call = |_: &[Unit], _: &ExtractOptions, _: &mut Diagnostics| -> Result<Value> {
            Ok(response.clone())
        };
        let mut d = Diagnostics::default();
        let result = rt
            .corpus_using(
                &files,
                &o,
                &mut ExtractionCache::default(),
                &mut d,
                &mut |_| {},
                &call,
            )
            .unwrap();
        (result, d.stderr.join("\n"))
    }

    fn ids(result: &Value) -> BTreeSet<String> {
        result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap().to_string())
            .collect()
    }

    /// Graphify 0.9.130 (#5884): counter-id rationale stubs go, with their
    /// edges and hyperedges; a concept-shaped rationale node stays.
    #[test]
    fn rationale_stub_nodes_are_dropped_from_merged_result() {
        let (result, err) = corpus_with(json!({
            "nodes": [
                {"id": "adr_offline_first", "source_file": "ADR.md", "file_type": "concept"},
                {"id": "adr_rationale_14", "label": "Offline first was chosen because mobile", "source_file": "ADR.md", "file_type": "rationale"},
                {"id": "adr_rationale_27", "label": "connectivity in target markets is unreliable", "source_file": "ADR.md", "file_type": "rationale"},
                {"id": "adr_eventual_consistency", "label": "Eventual Consistency", "source_file": "ADR.md", "file_type": "rationale"},
            ],
            "edges": [
                {"source": "adr_rationale_14", "target": "adr_offline_first", "source_file": "ADR.md"},
                {"source": "adr_eventual_consistency", "target": "adr_offline_first", "source_file": "ADR.md"},
            ],
            "hyperedges": [
                {"id": "h_bad", "nodes": ["adr_offline_first", "adr_rationale_14", "adr_rationale_27"], "source_file": "ADR.md"},
                {"id": "h_ok", "nodes": ["adr_offline_first", "adr_eventual_consistency"], "source_file": "ADR.md"},
            ],
            "input_tokens": 1, "output_tokens": 1,
        }));
        let ids = ids(&result);
        assert!(
            !ids.contains("adr_rationale_14") && !ids.contains("adr_rationale_27"),
            "{ids:?}"
        );
        assert!(
            ids.contains("adr_offline_first") && ids.contains("adr_eventual_consistency"),
            "{ids:?}"
        );
        assert_eq!(result["rationale_stubs_dropped"], 2);
        let edges = result["edges"].as_array().unwrap();
        assert!(edges.iter().all(|e| {
            !["adr_rationale_14", "adr_rationale_27"]
                .iter()
                .any(|stub| e["source"] == *stub || e["target"] == *stub)
        }));
        assert!(edges.iter().any(
            |e| e["source"] == "adr_eventual_consistency" && e["target"] == "adr_offline_first"
        ));
        let hyper: Vec<&str> = result["hyperedges"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|h| h["id"].as_str())
            .collect();
        assert_eq!(hyper, vec!["h_ok"]);
        assert!(err.contains("rationale-stub") && err.contains('2'), "{err}");
    }

    #[test]
    fn rationale_stub_drop_count_is_zero_when_no_stub_shaped_ids() {
        let (result, err) = corpus_with(json!({
            "nodes": [
                {"id": "adr_offline_first", "source_file": "ADR.md", "file_type": "concept"},
                {"id": "adr_eventual_consistency", "label": "Eventual Consistency", "source_file": "ADR.md", "file_type": "rationale"},
            ],
            "edges": [], "hyperedges": [],
            "input_tokens": 1, "output_tokens": 1,
        }));
        assert_eq!(result["rationale_stubs_dropped"], 0);
        assert_eq!(
            ids(&result),
            BTreeSet::from([
                "adr_offline_first".to_string(),
                "adr_eventual_consistency".to_string()
            ])
        );
        assert!(!err.contains("rationale-stub"), "{err}");
    }

    /// Graphify 0.9.130 (#6045): an edge touching a non-AST node is not
    /// `EXTRACTED`; one between two AST-origin nodes keeps it.
    #[test]
    fn extracted_confidence_follows_the_endpoints_origin() {
        let (result, _) = corpus_with(json!({
            "nodes": [
                {"id": "svc_class", "source_file": "src/svc.ts", "file_type": "code"},
                {"id": "ghost_method", "source_file": "src/svc.ts", "file_type": "code"},
            ],
            "edges": [{"source": "svc_class", "target": "ghost_method", "relation": "method", "confidence": "EXTRACTED", "source_file": "ADR.md"}],
            "hyperedges": [], "input_tokens": 1, "output_tokens": 1,
        }));
        assert_eq!(result["edges"][0]["confidence"], "INFERRED");
        let (result, _) = corpus_with(json!({
            "nodes": [
                {"id": "real_a", "source_file": "src/a.ts", "file_type": "code", "_origin": "ast"},
                {"id": "real_b", "source_file": "src/a.ts", "file_type": "code", "_origin": "ast"},
            ],
            "edges": [{"source": "real_a", "target": "real_b", "relation": "calls", "confidence": "EXTRACTED", "source_file": "src/a.ts"}],
            "hyperedges": [], "input_tokens": 1, "output_tokens": 1,
        }));
        assert_eq!(result["edges"][0]["confidence"], "EXTRACTED");
    }
}
