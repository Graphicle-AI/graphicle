// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/__main__.py, graphify/watch.py
//! Incremental rebuilds, conservative reconciliation, and filesystem watching.
use crate::extractors::resolution::resolved;
use crate::{Result, build, cluster, detect, export, extract, paths, security, watch_paths::*};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub fn root_marker_value(path: &Path) -> Result<String> {
    root_marker_value_for(path, paths::OUT_DIR.as_str())
}

/// Opt-in per-phase rebuild timing (`GRAPHICLE_WATCH_TIMING=1`), written to
/// stderr so stdout parity with upstream is untouched.
struct PhaseTimer {
    enabled: bool,
    start: Instant,
    last: Instant,
    phases: Vec<(&'static str, Duration)>,
    // GRAPHICLE_PROFILE=1: CPU seconds at the last mark and at the start.
    cpu_start: f64,
    cpu_last: f64,
}

impl PhaseTimer {
    fn new() -> Self {
        let now = Instant::now();
        let cpu = crate::profile::cpu_now();
        Self {
            enabled: std::env::var("GRAPHICLE_WATCH_TIMING").is_ok_and(|v| v == "1"),
            start: now,
            last: now,
            phases: vec![],
            cpu_start: cpu,
            cpu_last: cpu,
        }
    }
    fn mark(&mut self, name: &'static str) {
        let profiling = crate::profile::enabled();
        if self.enabled || profiling {
            let now = Instant::now();
            if profiling {
                let cpu = crate::profile::cpu_now();
                crate::profile::report(
                    &format!("rebuild.{name}"),
                    (now - self.last).as_secs_f64(),
                    cpu - self.cpu_last,
                );
                self.cpu_last = cpu;
            }
            self.phases.push((name, now - self.last));
            self.last = now;
        }
    }
    fn report(&self, tag: &str) {
        if crate::profile::enabled() {
            crate::profile::report(
                "rebuild.total",
                self.start.elapsed().as_secs_f64(),
                crate::profile::cpu_now() - self.cpu_start,
            );
        }
        if self.enabled {
            let parts = self
                .phases
                .iter()
                .map(|(n, d)| format!("{n}={:.1}ms", d.as_secs_f64() * 1000.0))
                .collect::<Vec<_>>()
                .join(" ");
            eprintln!(
                "[graphicle timing] {tag} total={:.1}ms {parts}",
                self.start.elapsed().as_secs_f64() * 1000.0
            );
        }
    }
}

/// `_graphify_root_marker_value` (upstream #3375): a shared absolute
/// `GRAPHICLE_OUT` records the resolved watch path so the marker stays
/// meaningful from any cwd; a relative one keeps the path as given.
pub fn root_marker_value_for(path: &Path, out_dir: &str) -> Result<String> {
    let marker = if Path::new(out_dir).is_absolute() {
        crate::fsutil::resolve_missing(path)?
    } else {
        path.to_path_buf()
    };
    Ok(marker.to_string_lossy().into_owned())
}

/// An unchanged Java or Kotlin file's `implements` edge in the resolution
/// context: the member passes walk a type's interfaces through it, as a full
/// build does, while the interface dispatch passes, which count implementers,
/// never read it.
pub(crate) const CONTEXT_IMPLEMENTS: &str = "context_implements";
/// The relation an unchanged file's stored edge carries into the resolution
/// context, or `None` when the context leaves that edge out.
pub(crate) fn context_relation<'a>(relation: &'a str, source_file: &str) -> Option<&'a str> {
    match relation {
        // Import edges come too (0.9.91): a TS field inherited from an
        // unchanged file is typed by that file's imports, as in a full
        // build. Go `embeds` edges complete an unchanged interface's method
        // set (Graphify 0.9.128, c4aa7646). An enum member (`case_of`) is no
        // type and no call target.
        "contains" | "method" | "inherits" | "imports" | "imports_from" | "embeds" | "case_of" => {
            Some(relation)
        }
        "implements"
            if [".java", ".kt", ".kts"]
                .iter()
                .any(|suffix| source_file.to_ascii_lowercase().ends_with(suffix)) =>
        {
            Some(CONTEXT_IMPLEMENTS)
        }
        _ => None,
    }
}

/// The resolver markers an unchanged file's stored nodes carry into an
/// incremental run's resolution context, for every path that builds one: a
/// marker an extractor sets but this list omits is dropped, and an edge a
/// full build finds goes missing after an update (Graphify 0.9.133, #6201).
pub(crate) const CONTEXT_MARKERS: [&str; 33] = [
    "_callable",
    "_callable_class",
    "_elixir_module",
    "_kotlin_class",
    "_rust_impl_key",
    "_rust_declaration_count",
    "_rust_ret",
    "_rust_fn_modules",
    "_ts_public_twin",
    "_py_property",
    "_java_ret",
    "_java_type",
    "_java_anonymous",
    "_ts_fields",
    "_ts_static_fields",
    "_ts_static_returns",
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
];

/// `.pending.lock`, opened to append. Windows also needs read access:
/// `LockFileEx` refuses a handle that may only append. The output folder
/// can come with the repository: a symbolic link at this name (or at the
/// other marker names below) is refused, never written through.
fn open_pending_lock(out: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true).read(cfg!(windows));
    crate::fsutil::open_write_no_follow(&out.join(".pending.lock"), &options)
}
/// A marker file in the output folder, opened to append without following
/// a symbolic link at its name.
fn open_marker_to_append(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    crate::fsutil::open_write_no_follow(path, &options)
}
/// Transitive callers/importers of deleted files.
#[allow(clippy::too_many_arguments)]
pub fn deleted_import_partners(
    targets: &[PathBuf],
    deleted: &BTreeSet<String>,
    code_files: &[PathBuf],
    stored_nodes: &[Value],
    stored_edges: &[Value],
    identity: &dyn Fn(&str) -> Option<String>,
    exclude: &dyn Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    invalidated_import_partners(
        targets,
        deleted,
        code_files,
        stored_nodes,
        stored_edges,
        identity,
        exclude,
    )
}
/// `_invalidated_import_partners` (Graphify 0.9.124, 8642931c, #5638;
/// 0.9.133, #6271): unchanged live files that import, re-export or include
/// a deleted or edited-Java file, directly or through barrels, and the
/// recorded peers of such a file's Java package, which need no import to use
/// it. A deletion removes the endpoints of an importer's edges, which a full
/// build gives an unresolved placeholder; a Java declaration edit can
/// retarget a call while every old node remains. An unchanged SQL file whose
/// edge (`contains` aside) ends in an invalidated file is one too: a full
/// build leaves it on a sourceless stub (Graphify 0.9.133, #6276).
/// `invalidated` holds identities as `identity` gives them.
pub fn invalidated_import_partners(
    targets: &[PathBuf],
    invalidated: &BTreeSet<String>,
    code_files: &[PathBuf],
    stored_nodes: &[Value],
    stored_edges: &[Value],
    identity: &dyn Fn(&str) -> Option<String>,
    exclude: &dyn Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    if invalidated.is_empty() {
        return vec![];
    }
    let mut corpus: BTreeMap<String, PathBuf> = BTreeMap::new();
    for path in code_files {
        let absolute = crate::detect_ignore::absolute_lexical(path);
        if exclude(&absolute) || !crate::inputs::is_file(&absolute) {
            continue;
        }
        if let Some(key) = identity(&absolute.to_string_lossy()) {
            corpus.insert(key, absolute);
        }
    }
    let mut node_source: HashMap<&str, String> = HashMap::new();
    let mut java_packages: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for node in stored_nodes {
        if let (Some(id), Some(sf)) = (
            node.get("id").and_then(Value::as_str),
            node.get("source_file")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty()),
        ) && let Some(key) = identity(sf)
        {
            if key.to_lowercase().ends_with(".java")
                && let Some(package) = node["_java_type"]["package"].as_str()
            {
                java_packages
                    .entry(package)
                    .or_default()
                    .insert(key.clone());
            }
            node_source.insert(id, key);
        }
    }
    let text = |e: &Value, k: &str| -> String {
        match e.get(k) {
            Some(Value::String(s)) => s.clone(),
            Some(v) if crate::build::truthy(v) => v.to_string(),
            _ => String::new(),
        }
    };
    let mut adj: HashMap<String, Vec<String>> = HashMap::new();
    for edge in stored_edges {
        if !["imports", "imports_from", "re_exports", "includes"]
            .contains(&edge.get("relation").and_then(Value::as_str).unwrap_or(""))
        {
            continue;
        }
        let Some(edge_file) = identity(&text(edge, "source_file")) else {
            continue;
        };
        if !corpus.contains_key(&edge_file) {
            continue;
        }
        if let Some(src) = node_source.get(text(edge, "source").as_str()) {
            adj.entry(src.clone()).or_default().push(edge_file.clone());
        }
        if let Some(tgt) = node_source.get(text(edge, "target").as_str()) {
            adj.entry(tgt.clone()).or_default().push(edge_file);
        }
    }
    let mut affected = invalidated.clone();
    for files in java_packages.into_values() {
        if !files.is_disjoint(invalidated) {
            affected.extend(files.into_iter().filter(|key| corpus.contains_key(key)));
        }
    }
    let mut queue: VecDeque<String> = affected.iter().cloned().collect();
    while let Some(dep) = queue.pop_front() {
        if let Some(importers) = adj.get(&dep) {
            for imp in importers {
                if affected.insert(imp.clone()) {
                    queue.push_back(imp.clone());
                }
            }
        }
    }
    // Only the invalidated files' own nodes disappear, so this does not
    // chain.
    for edge in stored_edges {
        if edge.get("relation").and_then(Value::as_str) == Some("contains") {
            continue;
        }
        let raw_file = text(edge, "source_file");
        if !raw_file.to_lowercase().ends_with(".sql") {
            continue;
        }
        if let Some(edge_file) = identity(&raw_file)
            && corpus.contains_key(&edge_file)
            && !affected.contains(&edge_file)
            && node_source
                .get(text(edge, "target").as_str())
                .is_some_and(|source| invalidated.contains(source))
        {
            affected.insert(edge_file);
        }
    }
    let have = targets
        .iter()
        .filter_map(|p| identity(&p.to_string_lossy()))
        .collect::<BTreeSet<_>>();
    affected
        .iter()
        .filter(|k| !invalidated.contains(*k) && !have.contains(*k))
        .filter_map(|k| corpus.get(k).cloned())
        .collect()
}
/// `_added_import_partners` (Graphify 0.9.125, b2b8ab4f, #5651): unchanged
/// files waiting on an unresolved import that an added file may satisfy.
/// An importer extracted before the file it imports existed holds an
/// unresolved-import placeholder (`a`, `ref_m`, `go_pkg_ex_p`) and none of
/// the edges a full build draws into the file; only re-extracting it
/// re-resolves them. A placeholder id ends with the module the import names:
/// the added file's stem (`api` for `api.d.ts`), or its directory for a
/// directory module (`index`, `__init__`, `mod`, or any Go file). Only
/// placeholders ending with one of those names as whole `_`-separated tokens
/// are followed; a same-named package only costs a re-extraction.
pub fn added_import_partners(
    targets: &[PathBuf],
    code_files: &[PathBuf],
    stored_nodes: &[Value],
    stored_edges: &[Value],
    identity: &dyn Fn(&str) -> Option<String>,
    exclude: &dyn Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut corpus: BTreeMap<String, PathBuf> = BTreeMap::new();
    for path in code_files {
        let absolute = crate::detect_ignore::absolute_lexical(path);
        if exclude(&absolute) || !crate::inputs::is_file(&absolute) {
            continue;
        }
        if let Some(key) = identity(&absolute.to_string_lossy()) {
            corpus.insert(key, absolute);
        }
    }
    let source_of = |v: &Value| -> Option<String> {
        v.get("source_file")
            .filter(|s| crate::build::truthy(s))
            .and_then(|s| identity(&crate::python_compat::string(s)))
    };
    let mut stored_sources = BTreeSet::new();
    let mut placeholders = BTreeSet::new();
    for node in stored_nodes {
        let Some(id) = node
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        match source_of(node) {
            Some(source) => {
                stored_sources.insert(source);
            }
            None => {
                placeholders.insert(id);
            }
        }
    }
    let have = targets
        .iter()
        .filter_map(|p| identity(&p.to_string_lossy()))
        .collect::<BTreeSet<_>>();
    let mut names = BTreeSet::new();
    let mut added_java = BTreeSet::new();
    for key in have.difference(&stored_sources) {
        let path = Path::new(key);
        if path.extension().is_some_and(|e| e == "java")
            && let Some(name) = path.file_name()
        {
            added_java.insert(name.to_string_lossy().into_owned());
        }
        let suffix = path
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
            .unwrap_or_default();
        let mut stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        // `./api` resolves to `api.d.ts` too: its module name is `api`.
        if [".ts", ".mts", ".cts"].contains(&suffix.as_str()) && stem.to_lowercase().ends_with(".d")
        {
            stem.truncate(stem.len() - 2);
        }
        let directory = suffix == ".go" || ["index", "__init__", "mod"].contains(&stem.as_str());
        let parent = path
            .parent()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let parts = if directory {
            vec![stem, parent]
        } else {
            vec![stem]
        };
        for part in parts {
            let name = crate::ids::make_id([part.as_str()]);
            if !name.is_empty() {
                names.insert(name);
            }
        }
    }
    if names.is_empty() {
        return vec![];
    }
    // A missing Java import can alias a same-named file of another package,
    // whose node has a source, so the placeholder check alone misses the
    // importer when the real file arrives (Graphify 0.9.133, #6236).
    let java_aliases = stored_nodes
        .iter()
        .filter(|_| !added_java.is_empty())
        .filter(|node| {
            let text = |key: &str| node.get(key).and_then(Value::as_str).unwrap_or("");
            text("label").ends_with(".java")
                && Path::new(&text("source_file").replace('\\', "/"))
                    .file_name()
                    .is_some_and(|name| added_java.contains(name.to_string_lossy().as_ref()))
        })
        .filter_map(|node| node.get("id").and_then(Value::as_str))
        .collect::<BTreeSet<_>>();
    let placeholders_all: HashSet<&str> = placeholders.iter().copied().collect();
    let names_set: HashSet<&str> = names.iter().map(String::as_str).collect();
    let waiting: HashSet<&str> = placeholders
        .into_iter()
        .filter(|id| {
            names_set.contains(id)
                || id
                    .match_indices('_')
                    .any(|(pos, _)| names_set.contains(&id[pos + 1..]))
        })
        .collect();
    let mut partners = BTreeSet::new();
    for edge in stored_edges {
        if !build::is_ast_tier(edge) {
            continue;
        }
        let target = edge.get("target").and_then(Value::as_str);
        // A Rust `use crate::m::f;` placeholders on the item it binds (`f`),
        // not the module, so an added `m.rs` never satisfies the id check:
        // the edge's own path segments between the root and the item name
        // the module (Graphify 0.9.127, #5725).
        let hit = target.is_some_and(|t| waiting.contains(t))
            || (target.is_some_and(|t| java_aliases.contains(t))
                && edge["relation"] == "imports"
                && edge["source_file"]
                    .as_str()
                    .is_some_and(|sf| sf.ends_with(".java")))
            || (target.is_some_and(|t| placeholders_all.contains(t))
                && edge
                    .get("_rust_use_module_path")
                    .and_then(|info| info.get("segments"))
                    .and_then(Value::as_array)
                    .filter(|segments| segments.len() > 2)
                    .is_some_and(|segments| {
                        segments[1..segments.len() - 1].iter().any(|segment| {
                            names.contains(&crate::ids::make_id([crate::python_compat::string(
                                segment,
                            )
                            .as_str()]))
                        })
                    }));
        if !hit {
            continue;
        }
        if let Some(owner) = source_of(edge)
            && !have.contains(&owner)
            && corpus.contains_key(&owner)
        {
            partners.insert(owner);
        }
    }
    partners
        .iter()
        .filter_map(|k| corpus.get(k).cloned())
        .collect()
}
/// `_GO_SKIP_RE` (Graphify 0.9.132, #6123): comments and string or rune
/// literals, blanked before the Go declarations scan so a `type T` inside
/// one is not taken for a declaration. Newlines are kept.
static GO_SKIP_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r#"//[^\n]*|/\*[\s\S]*?\*/|"(?:\\.|[^"\\\n])*"|`[^`]*`|'(?:\\.|[^'\\\n])*'"#)
        .unwrap()
});
/// `_GO_TOKEN_RE`: a Go identifier (a Unicode letter or `_`, then word
/// characters) or one bracket, `;` or newline.
static GO_TOKEN_RE: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"[^\W\d]\w*|[{}()\[\];\n]").unwrap());
/// `_GO_LABEL_RE`: the name a Go node's label starts with (`.M()` -> `M`).
static GO_LABEL_RE: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"^\.?([^\W\d]\w*)").unwrap());
/// `_go_declared_names` (Graphify 0.9.132, #6123): the top-level names a Go
/// file declares that its package can use unimported: `type T`, each spec
/// of a `type ( ... )` group, `func F` and `func (r R) M`, at any
/// indentation. Struct fields and interface methods (inside braces), and
/// anything in a comment or literal, are not declarations.
pub fn go_declared_names(path: &Path) -> BTreeSet<String> {
    let Ok(text) = crate::extractors::base::read_source_text(path, false) else {
        return BTreeSet::new();
    };
    let text = GO_SKIP_RE.replace_all(&text, |c: &regex::Captures<'_>| {
        let lines = c[0].matches('\n').count();
        if lines == 0 {
            " ".to_string()
        } else {
            "\n".repeat(lines)
        }
    });
    let tokens = GO_TOKEN_RE
        .find_iter(&text)
        .map(|m| m.as_str())
        .collect::<Vec<_>>();
    let punct = |t: &str| matches!(t, "{" | "}" | "(" | ")" | "[" | "]" | ";" | "\n");
    let mut names = BTreeSet::new();
    let (mut braces, mut parens) = (0i64, 0i64);
    // The paren depth inside an open `type ( ... )` group.
    let mut group: Option<i64> = None;
    // The next identifier in the group starts a spec.
    let mut spec_start = false;
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        match tok {
            "{" => braces += 1,
            "}" => braces = (braces - 1).max(0),
            "(" | "[" => parens += 1,
            ")" | "]" => {
                parens = (parens - 1).max(0);
                if group.is_some_and(|g| parens < g) {
                    group = None;
                }
            }
            _ => {}
        }
        if braces > 0 {
            i += 1;
            continue;
        }
        if let Some(g) = group {
            if tok == "\n" || tok == ";" || (tok == "(" && parens == g) {
                spec_start = parens == g;
            } else if spec_start && !matches!(tok, "(" | ")" | "[" | "]") {
                names.insert(tok.to_string());
                spec_start = false;
            }
            i += 1;
            continue;
        }
        if parens == 0
            && (tok == "type" || tok == "func")
            && (i == 0 || matches!(tokens[i - 1], "\n" | ";"))
        {
            let mut j = i + 1;
            while j < tokens.len() && tokens[j] == "\n" {
                j += 1;
            }
            if tok == "type" && j < tokens.len() && tokens[j] == "(" {
                parens += 1;
                group = Some(parens);
                spec_start = true;
                i = j + 1;
                continue;
            }
            if tok == "func" && j < tokens.len() && tokens[j] == "(" {
                // Skip the receiver `(r *R)`.
                let mut depth = 0i64;
                while j < tokens.len() {
                    depth += match tokens[j] {
                        "(" => 1,
                        ")" => -1,
                        _ => 0,
                    };
                    j += 1;
                    if depth == 0 {
                        break;
                    }
                }
            }
            if j < tokens.len() && !punct(tokens[j]) {
                names.insert(tokens[j].to_string());
            }
            i = j;
            continue;
        }
        i += 1;
    }
    names
}
/// `_go_package_partners` (Graphify 0.9.132, #6123): unchanged Go files
/// whose same-package reference a changed file moves. A Go file names the
/// types and functions of its own package with no import, and their ids are
/// scoped to the package, not the file, so no import edge ties a sibling's
/// `embeds` or `references` edge to the file that declares the type. A
/// sibling in a changed file's directory is re-extracted only when one of
/// its AST edges ends on a placeholder a changed file now declares, or on a
/// node of a changed or deleted file whose name that file no longer
/// declares. Moving a declaration between two files widens nothing.
/// `changed` are the changed files only (an importer the chain widened has
/// the same declarations as before); `already` every file the run already
/// re-extracts.
#[allow(clippy::too_many_arguments)]
pub fn go_package_partners(
    changed: &[PathBuf],
    deleted: &BTreeSet<String>,
    code_files: &[PathBuf],
    stored_nodes: &[Value],
    stored_edges: &[Value],
    identity: &dyn Fn(&str) -> Option<String>,
    exclude: &dyn Fn(&Path) -> bool,
    already: &[PathBuf],
) -> Vec<PathBuf> {
    let is_go = |key: &str| key.to_lowercase().ends_with(".go");
    let mut have: BTreeMap<String, PathBuf> = BTreeMap::new();
    for p in changed {
        if let Some(key) = identity(&p.to_string_lossy())
            && is_go(&key)
        {
            have.insert(key, crate::detect_ignore::absolute_lexical(p));
        }
    }
    let gone = deleted
        .iter()
        .filter(|k| is_go(k))
        .cloned()
        .collect::<BTreeSet<_>>();
    if have.is_empty() && gone.is_empty() {
        return vec![];
    }
    let parent = |key: &str| {
        Path::new(key)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let dirs = have
        .keys()
        .chain(gone.iter())
        .map(|k| parent(k))
        .collect::<BTreeSet<_>>();
    // Files the run already re-extracts need no widening of their own.
    let mut skip = have.keys().cloned().collect::<BTreeSet<_>>();
    skip.extend(
        already
            .iter()
            .filter_map(|p| identity(&p.to_string_lossy())),
    );
    let mut corpus: BTreeMap<String, PathBuf> = BTreeMap::new();
    for path in code_files {
        let absolute = crate::detect_ignore::absolute_lexical(path);
        if exclude(&absolute) || !crate::inputs::is_file(&absolute) {
            continue;
        }
        if let Some(key) = identity(&absolute.to_string_lossy())
            && is_go(&key)
            && !skip.contains(&key)
            && dirs.contains(&parent(&key))
        {
            corpus.insert(key, absolute);
        }
    }
    if corpus.is_empty() {
        return vec![];
    }
    let declared = have
        .iter()
        .map(|(key, path)| (key.clone(), go_declared_names(path)))
        .collect::<BTreeMap<_, _>>();
    let declared_ids = declared
        .values()
        .flatten()
        .map(|name| crate::ids::make_id([name.as_str()]))
        .filter(|id| !id.is_empty())
        .collect::<BTreeSet<_>>();
    let source_of = |v: &Value| -> Option<String> {
        v.get("source_file")
            .filter(|s| crate::build::truthy(s))
            .and_then(|s| identity(&crate::python_compat::string(s)))
    };
    let mut ends: BTreeSet<&str> = BTreeSet::new();
    for node in stored_nodes {
        let Some(id) = node
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(source) = source_of(node) else {
            // A placeholder a changed file now declares.
            if declared_ids.contains(id) {
                ends.insert(id);
            }
            continue;
        };
        if gone.contains(&source) {
            ends.insert(id);
        } else if let Some(names) = declared.get(&source) {
            let label = node
                .get("label")
                .filter(|l| crate::build::truthy(l))
                .map(crate::python_compat::string)
                .unwrap_or_default();
            let file_name = Path::new(&source)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if label == file_name {
                // The file node itself, not a declaration.
                continue;
            }
            if let Some(m) = GO_LABEL_RE.captures(&label)
                && !names.contains(&m[1])
            {
                ends.insert(id);
            }
        }
    }
    if ends.is_empty() {
        return vec![];
    }
    let mut partners = BTreeSet::new();
    for edge in stored_edges {
        if !build::is_ast_tier(edge)
            || !edge
                .get("target")
                .and_then(Value::as_str)
                .is_some_and(|t| ends.contains(t))
        {
            continue;
        }
        if let Some(owner) = source_of(edge)
            && corpus.contains_key(&owner)
        {
            partners.insert(owner);
        }
    }
    partners
        .iter()
        .filter_map(|k| corpus.get(k).cloned())
        .collect()
}
/// `_JS_REEXPORT_RE` (Graphify 0.9.124, #5636): `export * from`, `export *
/// as ns from`, `export { a, b as c } from`, `export type { T } from`. A match
/// inside a comment only widens the re-extraction.
static JS_REEXPORT_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    // Whitespace or comments between the tokens (Graphify 0.9.126, 572907f8).
    let gap = r"(?:\s|/\*[\s\S]*?\*/|//[^\n]*)*";
    regex::Regex::new(&format!(
        r#"\bexport{gap}(?:type\b{gap})?(?:\*{gap}(?:as\b{gap}[\w$]+{gap})?|\{{[^}}]*\}}{gap})from{gap}['"]"#
    ))
        .unwrap()
});
fn is_js_source(source: &str) -> bool {
    let suffix = Path::new(source)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    crate::extractors::models::JS_CACHE_BYPASS_SUFFIXES.contains(&suffix.as_str())
}
/// `_js_module_keys` (Graphify 0.9.126, 340ca1c1): the import paths a JS/TS
/// file answers to, without the extension: `lib/m.ts` answers `lib/m`,
/// `lib/index.ts` also `lib`, `api.d.ts` answers `api`.
fn js_module_keys(source: &str) -> BTreeSet<String> {
    let path = Path::new(source);
    let mut stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if stem.to_lowercase().ends_with(".d") {
        stem.truncate(stem.len() - 2);
    }
    let parent = path.parent().unwrap_or(Path::new(""));
    let mut keys = BTreeSet::from([parent.join(&stem).to_string_lossy().replace('\\', "/")]);
    if stem == "index" {
        keys.insert(parent.to_string_lossy().replace('\\', "/"));
    }
    keys
}
/// `_js_shadowed_importers` (Graphify 0.9.126, 340ca1c1, #5724): unchanged
/// JS/TS files whose import an added file now resolves instead. `./index`
/// resolves to `index.js` until `index.ts` is added beside it, and `./lib`
/// to `lib/index.ts` until `lib.ts` is added; the importer kept its edges to
/// the old target, so it is re-extracted when an added JS/TS file answers to
/// the same import path as a file it imports. Over-selecting only costs a
/// re-extraction.
pub fn js_shadowed_importers(
    targets: &[PathBuf],
    code_files: &[PathBuf],
    stored_nodes: &[Value],
    stored_edges: &[Value],
    identity: &dyn Fn(&str) -> Option<String>,
    exclude: &dyn Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut corpus: BTreeMap<String, PathBuf> = BTreeMap::new();
    for path in code_files {
        let absolute = crate::detect_ignore::absolute_lexical(path);
        if exclude(&absolute) || !crate::inputs::is_file(&absolute) {
            continue;
        }
        if let Some(key) = identity(&absolute.to_string_lossy()) {
            corpus.insert(key, absolute);
        }
    }
    let source_of = |v: &Value| -> Option<String> {
        v.get("source_file")
            .filter(|s| crate::build::truthy(s))
            .and_then(|s| identity(&crate::python_compat::string(s)))
    };
    let mut node_source: BTreeMap<&str, String> = BTreeMap::new();
    for node in stored_nodes {
        if let (Some(id), Some(source)) = (node.get("id").and_then(Value::as_str), source_of(node))
        {
            node_source.insert(id, source);
        }
    }
    let stored_sources = node_source.values().cloned().collect::<BTreeSet<_>>();
    let have = targets
        .iter()
        .filter_map(|p| identity(&p.to_string_lossy()))
        .collect::<BTreeSet<_>>();
    let mut added_keys = BTreeSet::new();
    for source in have.difference(&stored_sources) {
        if is_js_source(source) {
            added_keys.extend(js_module_keys(source));
        }
    }
    if added_keys.is_empty() {
        return vec![];
    }
    let mut partners = BTreeSet::new();
    for edge in stored_edges {
        let relation = edge.get("relation").and_then(Value::as_str).unwrap_or("");
        if !["imports", "imports_from", "re_exports"].contains(&relation) {
            continue;
        }
        let Some(owner) = source_of(edge) else {
            continue;
        };
        if have.contains(&owner) || !corpus.contains_key(&owner) || !is_js_source(&owner) {
            continue;
        }
        if let Some(target) = edge
            .get("target")
            .and_then(Value::as_str)
            .and_then(|t| node_source.get(t))
            && *target != owner
            && is_js_source(target)
            && !js_module_keys(target).is_disjoint(&added_keys)
        {
            partners.insert(owner);
        }
    }
    partners
        .iter()
        .filter_map(|k| corpus.get(k).cloned())
        .collect()
}
/// `_PY_SHADOW_SUFFIXES` (Graphify 0.9.127, 4cb0331c).
const PY_SHADOW_SUFFIXES: [&str; 2] = [".py", ".pyi"];
/// `_has_py_import`: whether a Python file holds an import statement. Read
/// through [`crate::extractors::base::read_source_text`] (remote paths
/// refused); an unreadable file has none.
fn has_py_import(path: &Path) -> bool {
    static IMPORT_STMT: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?:^|\n)\s*(?:from\b|import\b)").unwrap());
    crate::extractors::base::read_source_text(path, false)
        .is_ok_and(|text| IMPORT_STMT.is_match(&text))
}
/// `_py_shadowed_targets` (Graphify 0.9.127, 4cb0331c): the existing Python
/// files whose importers may re-resolve when `source` is added, and the
/// enclosing package `__init__` files, checked directly because a package
/// `__init__.py` holding `from . import mod` has no self-import edge. For
/// `pkg/mod.py`: `pkg/__init__.py(i)` and the sibling `mod.py(i)`. For
/// `pkg/sub/__init__.py`: the sibling `__init__`, the parent
/// `pkg/__init__.py(i)` and the module `pkg/sub.py(i)` the package shadows.
fn py_shadowed_targets(source: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let posix = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let path = Path::new(source);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parent = path.parent().unwrap_or(Path::new(""));
    let mut targets = BTreeSet::new();
    let mut enclosing = BTreeSet::new();
    if stem == "__init__" {
        for suffix in PY_SHADOW_SUFFIXES {
            let sibling = posix(&parent.join(format!("__init__{suffix}")));
            if sibling != source {
                targets.insert(sibling);
            }
        }
        if let Some(name) = parent.file_name().filter(|n| !n.is_empty())
            && let Some(grand) = parent.parent().filter(|g| *g != parent)
        {
            let name = name.to_string_lossy();
            for suffix in PY_SHADOW_SUFFIXES {
                targets.insert(posix(&grand.join(format!("{name}{suffix}"))));
                let init = posix(&grand.join(format!("__init__{suffix}")));
                targets.insert(init.clone());
                enclosing.insert(init);
            }
        }
    } else {
        for suffix in PY_SHADOW_SUFFIXES {
            let sibling = posix(&parent.join(format!("{stem}{suffix}")));
            if sibling != source {
                targets.insert(sibling);
            }
            let init = posix(&parent.join(format!("__init__{suffix}")));
            targets.insert(init.clone());
            enclosing.insert(init);
        }
    }
    (targets, enclosing)
}
/// `_py_shadowed_importers` (Graphify 0.9.127, 4cb0331c): unchanged Python
/// files whose import can now bind to an added module or package, and the
/// enclosing package `__init__` files that import anything. Since Graphify
/// 0.9.132 (#6119) also the importers of an edited package initializer: a
/// client owns the call to the concrete definition, so changing only the
/// package's re-export left it on the old one. The importers of the
/// symbols the edited initializer re-exported count too, and a parent
/// package that re-exports again is followed, each initializer once.
pub fn py_shadowed_importers(
    targets: &[PathBuf],
    code_files: &[PathBuf],
    stored_nodes: &[Value],
    stored_edges: &[Value],
    identity: &dyn Fn(&str) -> Option<String>,
    exclude: &dyn Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut corpus: BTreeMap<String, PathBuf> = BTreeMap::new();
    for path in code_files {
        let suffix = path
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
            .unwrap_or_default();
        if !PY_SHADOW_SUFFIXES.contains(&suffix.as_str()) {
            continue;
        }
        let absolute = crate::detect_ignore::absolute_lexical(path);
        if exclude(&absolute) || !crate::inputs::is_file(&absolute) {
            continue;
        }
        if let Some(key) = identity(&absolute.to_string_lossy()) {
            corpus.insert(key, absolute);
        }
    }
    let is_init = |key: &str| {
        corpus
            .get(key)
            .is_some_and(|p| p.file_name().is_some_and(|n| n == "__init__.py"))
    };
    let source_of = |v: &Value| -> Option<String> {
        v.get("source_file")
            .filter(|s| crate::build::truthy(s))
            .and_then(|s| identity(&crate::python_compat::string(s)))
    };
    let mut node_source: BTreeMap<&str, String> = BTreeMap::new();
    for node in stored_nodes {
        if let (Some(id), Some(source)) = (node.get("id").and_then(Value::as_str), source_of(node))
        {
            node_source.insert(id, source);
        }
    }
    let stored_sources = node_source.values().cloned().collect::<BTreeSet<_>>();
    let have = targets
        .iter()
        .filter_map(|p| identity(&p.to_string_lossy()))
        .collect::<BTreeSet<_>>();
    let mut shadowed = BTreeSet::new();
    let mut enclosing = BTreeSet::new();
    for source in have.difference(&stored_sources) {
        if corpus.contains_key(source) {
            let (t, e) = py_shadowed_targets(source);
            shadowed.extend(t);
            enclosing.extend(e);
        }
    }
    // Even an initializer with no previous exports can gain its first one.
    let mut changed_inits = have
        .intersection(&stored_sources)
        .filter(|key| is_init(key))
        .cloned()
        .collect::<BTreeSet<_>>();
    if shadowed.is_empty() && changed_inits.is_empty() {
        return vec![];
    }
    let mut watched = shadowed.clone();
    let mut exported: BTreeSet<&str> = BTreeSet::new();
    if !changed_inits.is_empty() {
        watched.extend(corpus.keys().filter(|key| is_init(key)).cloned());
        // A function-local import may only have the resolved symbol edge,
        // and a reciprocal package import can lose its file edge on merge:
        // the importers of those exact symbols are revisited too.
        exported = stored_edges
            .iter()
            .filter(|e| {
                e.get("_python_reexport_names")
                    .is_some_and(crate::build::truthy)
                    && e.get("source")
                        .map(crate::python_compat::string)
                        .and_then(|s| node_source.get(s.as_str()))
                        .is_some_and(|s| changed_inits.contains(s))
            })
            .filter_map(|e| e.get("target").and_then(Value::as_str))
            .collect();
    }
    let mut partners = BTreeSet::new();
    let mut importers: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for edge in stored_edges {
        let relation = edge.get("relation").and_then(Value::as_str).unwrap_or("");
        if !["imports", "imports_from", "re_exports"].contains(&relation) {
            continue;
        }
        let Some(target_id) = edge.get("target").and_then(Value::as_str) else {
            continue;
        };
        let via_symbol = relation == "imports" && exported.contains(target_id);
        let Some(target) = node_source.get(target_id) else {
            continue;
        };
        if !watched.contains(target) && !via_symbol {
            continue;
        }
        let Some(owner) = source_of(edge) else {
            continue;
        };
        if owner == *target || have.contains(&owner) || !corpus.contains_key(&owner) {
            continue;
        }
        if via_symbol || shadowed.contains(target) {
            partners.insert(owner.clone());
        }
        if !changed_inits.is_empty() && watched.contains(target) {
            importers.entry(target.clone()).or_default().insert(owner);
        }
    }
    // A parent package can re-export the name again: stop at ordinary
    // clients and visit each initializer once, import cycles included.
    changed_inits.extend(partners.iter().filter(|p| is_init(p)).cloned());
    let mut pending = changed_inits.iter().cloned().collect::<Vec<_>>();
    while let Some(next) = pending.pop() {
        for importer in importers.get(&next).into_iter().flatten() {
            partners.insert(importer.clone());
            if is_init(importer) && changed_inits.insert(importer.clone()) {
                pending.push(importer.clone());
            }
        }
    }
    for init in enclosing {
        if !have.contains(&init)
            && let Some(path) = corpus.get(&init)
            && has_py_import(path)
        {
            partners.insert(init);
        }
    }
    partners
        .iter()
        .filter_map(|k| corpus.get(k).cloned())
        .collect()
}
/// `_js_barrel_importers` (Graphify 0.9.124, 937a7cf7, #5636): unchanged
/// JS/TS files that resolved an import through a changed or deleted barrel,
/// and through importers that are barrels themselves. A barrel had a
/// `re_exports` edge in the stored graph, or is a changed target whose new
/// source re-exports. Re-extracting them re-resolves the edges they own.
pub fn js_barrel_importers(
    targets: &[PathBuf],
    deleted: &BTreeSet<String>,
    code_files: &[PathBuf],
    stored_nodes: &[Value],
    stored_edges: &[Value],
    identity: &dyn Fn(&str) -> Option<String>,
    exclude: &dyn Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let key = |p: &Path| {
        crate::detect_ignore::absolute_lexical(p)
            .to_string_lossy()
            .replace('\\', "/")
    };
    let mut corpus: BTreeMap<String, PathBuf> = BTreeMap::new();
    for path in code_files {
        let absolute = crate::detect_ignore::absolute_lexical(path);
        if !exclude(&absolute) && crate::inputs::is_file(&absolute) {
            corpus.insert(key(&absolute), absolute);
        }
    }
    let source_of = |v: &Value, k: &str| identity(v.get(k).and_then(Value::as_str).unwrap_or(""));
    let mut node_source: BTreeMap<&str, String> = BTreeMap::new();
    for node in stored_nodes {
        if let (Some(id), Some(source)) = (
            node.get("id").and_then(Value::as_str),
            source_of(node, "source_file"),
        ) {
            node_source.insert(id, source);
        }
    }
    let mut barrels: BTreeSet<String> = BTreeSet::new();
    let mut importers: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for edge in stored_edges {
        let relation = edge.get("relation").and_then(Value::as_str).unwrap_or("");
        let Some(owner) = source_of(edge, "source_file") else {
            continue;
        };
        if !is_js_source(&owner) || !["imports", "imports_from", "re_exports"].contains(&relation) {
            continue;
        }
        if relation == "re_exports" {
            barrels.insert(owner.clone());
        }
        if let Some(target) = edge
            .get("target")
            .and_then(Value::as_str)
            .and_then(|t| node_source.get(t))
            && *target != owner
            && is_js_source(target)
        {
            importers.entry(target.clone()).or_default().insert(owner);
        }
    }
    let have = targets.iter().map(|p| key(p)).collect::<BTreeSet<_>>();
    // A changed module that re-exports for the first time: its new source
    // is the only evidence.
    for source in &have {
        if !barrels.contains(source)
            && is_js_source(source)
            && crate::extractors::base::read_source_text(Path::new(source), false)
                .is_ok_and(|text| JS_REEXPORT_RE.is_match(&text))
        {
            barrels.insert(source.clone());
        }
    }
    let mut pending: Vec<String> = have
        .iter()
        .chain(deleted.iter())
        .filter(|s| barrels.contains(*s))
        .cloned()
        .collect();
    let mut seen: BTreeSet<String> = pending.iter().cloned().collect();
    let mut found: BTreeSet<String> = BTreeSet::new();
    while let Some(barrel) = pending.pop() {
        for importer in importers.get(&barrel).into_iter().flatten() {
            if !seen.insert(importer.clone()) {
                continue;
            }
            found.insert(importer.clone());
            if barrels.contains(importer) {
                pending.push(importer.clone());
            }
        }
    }
    found
        .iter()
        .filter(|k| !have.contains(*k))
        .filter_map(|k| corpus.get(k).cloned())
        .collect()
}
/// `_kotlin_callback_partners` (Graphify 0.9.133, #6237): unchanged
/// Kotlin files with a call a callback parameter may hide, when a type one of
/// its inputs names appears, disappears or becomes an alias.
pub fn kotlin_callback_partners(
    targets: &[PathBuf],
    deleted: &BTreeSet<String>,
    code_files: &[PathBuf],
    stored_nodes: &[Value],
    identity: &dyn Fn(&str) -> Option<String>,
    exclude: &dyn Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    /// Kotlin names, backquoted ones whole.
    static TOKEN_RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"`[^`\n]+`|\w+").unwrap());
    let is_kotlin = |path: &str| {
        let path = path.to_lowercase();
        path.ends_with(".kt") || path.ends_with(".kts")
    };
    let changed: Vec<&PathBuf> = targets
        .iter()
        .filter(|p| is_kotlin(&p.to_string_lossy()))
        .collect();
    let mut touched: BTreeSet<String> = deleted.iter().filter(|k| is_kotlin(k)).cloned().collect();
    if changed.is_empty() && touched.is_empty() {
        return vec![];
    }
    let source = |n: &Value| -> Option<String> {
        n["source_file"]
            .as_str()
            .filter(|sf| !sf.is_empty())
            .and_then(identity)
    };
    let inputs = |n: &Value| -> BTreeSet<String> {
        n["_kotlin_callback_inputs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    };
    let callers: Vec<(&Value, BTreeSet<String>)> = stored_nodes
        .iter()
        .map(|n| (n, inputs(n)))
        .filter(|(_, names)| !names.is_empty())
        .collect();
    if callers.is_empty() {
        return vec![];
    }
    let watched: BTreeSet<&String> = callers.iter().flat_map(|(_, names)| names).collect();
    touched.extend(
        changed
            .iter()
            .filter_map(|p| identity(&p.to_string_lossy())),
    );
    let mut names: BTreeSet<String> = stored_nodes
        .iter()
        .filter(|n| build::truthy(&n["_callable_class"]))
        .filter_map(|n| Some((n, n["label"].as_str()?.trim_matches('`').to_string())))
        .filter(|(n, label)| {
            watched.contains(label) && source(n).is_some_and(|key| touched.contains(&key))
        })
        .map(|(_, label)| label)
        .collect();
    // A Kotlin declaration need not match its file's name. A name found in
    // the text only widens the run; the resolver still wants one class.
    for path in changed {
        if let Ok(text) = crate::extractors::base::read_source_text(path, false) {
            names.extend(
                TOKEN_RE
                    .find_iter(&text)
                    .map(|token| token.as_str().trim_matches('`').to_string())
                    .filter(|token| watched.contains(token)),
            );
        }
    }
    let affected: BTreeSet<String> = callers
        .iter()
        .filter(|(_, inputs)| !names.is_disjoint(inputs))
        .filter_map(|(n, _)| source(n))
        .collect();
    live_files(&affected, code_files, identity, exclude)
}
/// `_java_constructor_callers` (Graphify 0.9.133, #6254): unchanged Java
/// files with a call to a type or constructor of a changed file: a new or
/// removed constructor moves the call between the two.
pub fn java_constructor_callers(
    targets: &[PathBuf],
    code_files: &[PathBuf],
    stored_nodes: &[Value],
    stored_edges: &[Value],
    identity: &dyn Fn(&str) -> Option<String>,
    exclude: &dyn Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let changed: BTreeSet<String> = targets
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "java"))
        .filter_map(|p| identity(&p.to_string_lossy()))
        .collect();
    if changed.is_empty() {
        return vec![];
    }
    let java_source = |v: &Value| -> Option<String> {
        v["source_file"]
            .as_str()
            .filter(|sf| sf.ends_with(".java"))
            .and_then(identity)
    };
    let constructed: BTreeSet<&str> = stored_nodes
        .iter()
        .filter(|n| {
            (build::truthy(&n["_java_type"]) || n["metadata"]["kind"] == "constructor")
                && build::is_ast_tier(n)
                && java_source(n).is_some_and(|key| changed.contains(&key))
        })
        .filter_map(|n| n["id"].as_str())
        .collect();
    if constructed.is_empty() {
        return vec![];
    }
    let callers: BTreeSet<String> = stored_edges
        .iter()
        .filter(|e| {
            e["relation"] == "calls"
                && e["target"]
                    .as_str()
                    .is_some_and(|id| constructed.contains(id))
                && build::is_ast_tier(e)
        })
        .filter_map(java_source)
        .filter(|key| !changed.contains(key))
        .collect();
    let java: Vec<PathBuf> = code_files
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "java"))
        .cloned()
        .collect();
    live_files(&callers, &java, identity, exclude)
}
/// Unchanged Blood files that may call by its path what a changed, added or
/// deleted Blood file gained or lost ([`crate::blood_dispatch`]).
fn blood_callers(
    targets: &[PathBuf],
    deleted: &BTreeSet<String>,
    code_files: &[PathBuf],
    stored_nodes: &[Value],
    stored_edges: &[Value],
    identity: &dyn Fn(&str) -> Option<String>,
    exclude: &dyn Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let declarations = crate::blood_dispatch::changed_declarations(
        targets,
        deleted,
        stored_nodes,
        stored_edges,
        identity,
    );
    if declarations.is_empty() {
        return vec![];
    }
    let key = |p: &PathBuf| identity(&p.to_string_lossy());
    let changed: BTreeSet<String> = targets.iter().filter_map(key).collect();
    let others = code_files
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "blood"))
        .filter_map(key)
        .filter(|key| !changed.contains(key))
        .collect();
    let mut callers = live_files(&others, code_files, identity, exclude);
    callers.retain(|p| crate::blood_dispatch::may_name(p, &declarations));
    callers
}
/// The files of `code_files` whose identity is in `wanted`, in their order,
/// without the excluded and the missing ones.
fn live_files(
    wanted: &BTreeSet<String>,
    code_files: &[PathBuf],
    identity: &dyn Fn(&str) -> Option<String>,
    exclude: &dyn Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    if wanted.is_empty() {
        return vec![];
    }
    code_files
        .iter()
        .map(|p| crate::detect_ignore::absolute_lexical(p))
        .filter(|p| {
            identity(&p.to_string_lossy()).is_some_and(|key| wanted.contains(&key))
                && !exclude(p)
                && crate::inputs::is_file(p)
        })
        .collect()
}
/// `_incremental_partners`: the unchanged files an incremental run
/// re-extracts along with `targets`, in the order they are extracted.
///
/// Chained widening: id-collision partners (Graphify 0.9.121) and Java
/// constructor callers, the callers of a class that gained or lost its
/// constructor in the languages of [`crate::construction_calls`], the Blood
/// callers of a declaration that came or went, then the
/// importers of any deleted or edited Java file (`includes` partials too),
/// then the importers waiting on a
/// placeholder an added file may satisfy (0.9.125, #5651), the Go files of a
/// changed file's package (0.9.132, #6123) and the Kotlin callers a changed
/// type may decide, then the JS/TS and Python importers whose import an added
/// file now resolves or shadows (0.9.126, #5724; 0.9.127, 4cb0331c), then the
/// JS/TS importers of any barrel among them (0.9.124, #5636).
#[allow(clippy::too_many_arguments)]
pub fn incremental_partners(
    targets: &[PathBuf],
    deleted: &BTreeSet<String>,
    code_files: &[PathBuf],
    nodes: &[Value],
    edges: &[Value],
    identity: &dyn Fn(&str) -> Option<String>,
    root: &Path,
    exclude: &dyn Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let collide = |widened: &[PathBuf]| {
        id_collision_partners(
            widened, deleted, code_files, nodes, identity, root, exclude, edges,
        )
    };
    let mut collision = collide(targets);
    let mut widened = targets.to_vec();
    widened.extend(collision.iter().cloned());
    let first = widened.len();
    widened.extend(java_constructor_callers(
        targets, code_files, nodes, edges, identity, exclude,
    ));
    widened.extend(live_files(
        &crate::construction_calls::stale_callers(targets, nodes, edges, identity),
        code_files,
        identity,
        exclude,
    ));
    widened.extend(blood_callers(
        targets, deleted, code_files, nodes, edges, identity, exclude,
    ));
    let mut invalidated = deleted.clone();
    invalidated.extend(
        targets
            .iter()
            .filter(|p| p.to_string_lossy().to_lowercase().ends_with(".java"))
            .filter_map(|p| identity(&p.to_string_lossy())),
    );
    widened.extend(invalidated_import_partners(
        &widened,
        &invalidated,
        code_files,
        nodes,
        edges,
        identity,
        exclude,
    ));
    widened.extend(added_import_partners(
        &widened, code_files, nodes, edges, identity, exclude,
    ));
    // Only the changed files: an importer the chain widened has the same
    // declarations as last time, so it neither declares nor drops a name.
    let go_package = go_package_partners(
        targets, deleted, code_files, nodes, edges, identity, exclude, &widened,
    );
    let kotlin = kotlin_callback_partners(targets, deleted, code_files, nodes, identity, exclude);
    widened.extend(go_package);
    widened.extend(kotlin);
    widened.extend(js_shadowed_importers(
        &widened, code_files, nodes, edges, identity, exclude,
    ));
    widened.extend(py_shadowed_importers(
        &widened, code_files, nodes, edges, identity, exclude,
    ));
    widened.extend(js_barrel_importers(
        &widened, deleted, code_files, nodes, edges, identity, exclude,
    ));
    // A file the chain adds after the collision pass needs its own collision
    // partners, or it is re-extracted alone and loses the salt a full build
    // gives (Graphify 0.9.128, 9e1ea4f0). They go right after the first ones:
    // names that several files declare are settled by the order the files are
    // extracted in.
    let later = widened.split_off(first);
    if !later.is_empty() {
        widened.extend(later.iter().cloned());
        collision.extend(collide(&widened));
    }
    let lexical = |p: &PathBuf| crate::detect_ignore::absolute_lexical(p);
    let mut seen: BTreeSet<PathBuf> = targets.iter().map(lexical).collect();
    collision
        .into_iter()
        .chain(later)
        .filter(|p| seen.insert(lexical(p)))
        .collect()
}
/// `_salted_stub_holders` (Graphify 0.9.127, 3ede0a29, #5800): bare id ->
/// the files that hold a path-salted sourceless stub of it. A type no file
/// defines (Swift `Int`) is a sourceless stub; when two files of one batch
/// reference it, extraction salts a copy per file (`a_swift_int`,
/// `b_swift_int`). The stored stub has no `source_file`, so its owner is
/// read from its edges: a salted copy is referenced from one file only, its
/// id starts with that file's `make_id(<path>)_` prefix, and the rest of
/// the id is the id of its label (which keeps out a bare stub whose own name
/// merely starts like the path).
pub fn salted_stub_holders(
    stored_nodes: &[Value],
    stored_edges: &[Value],
    identity: &dyn Fn(&str) -> Option<String>,
    root: &Path,
) -> BTreeMap<String, BTreeSet<String>> {
    let stubs = stored_nodes
        .iter()
        .filter(|n| !n.get("source_file").is_some_and(crate::build::truthy))
        .filter_map(|n| {
            let id = n
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())?;
            Some((id, n.get("label").and_then(Value::as_str)))
        })
        .collect::<BTreeMap<_, _>>();
    if stubs.is_empty() {
        return BTreeMap::new();
    }
    let mut referrers: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for edge in stored_edges {
        let Some(source_file) = edge
            .get("source_file")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        for end in ["target", "source"] {
            if let Some(end) = edge.get(end).and_then(Value::as_str)
                && stubs.contains_key(end)
            {
                referrers.entry(end).or_default().insert(source_file);
            }
        }
    }
    let root = crate::detect_ignore::absolute_lexical(root);
    let mut owners: BTreeMap<&str, Option<(String, String)>> = BTreeMap::new();
    let mut holders: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (nid, files) in referrers {
        if files.len() != 1 {
            continue;
        }
        let raw = *files.iter().next().unwrap();
        let owner = owners
            .entry(raw)
            .or_insert_with(|| {
                let source = identity(raw)?;
                let rel = crate::detect_ignore::absolute_lexical(Path::new(&source))
                    .strip_prefix(&root)
                    .ok()?
                    .to_string_lossy()
                    .replace('\\', "/");
                let prefix = format!("{}_", crate::ids::make_id([rel.as_str()]));
                Some((source, prefix))
            })
            .clone();
        let Some((source, prefix)) = owner else {
            continue;
        };
        let Some(bare) = nid.strip_prefix(&prefix).filter(|b| !b.is_empty()) else {
            continue;
        };
        if stubs[nid].is_some_and(|label| crate::ids::make_id([label]) == bare) {
            holders.entry(bare.to_string()).or_default().insert(source);
        }
    }
    holders
}
/// `_context_salted_stub_ids` (Graphify 0.9.127, #5800): the bare stub ids
/// a live file outside this run's batch already holds salted. A
/// re-extracted file referencing the same type salts its copy too, as a
/// full build would. `live` holds the identities of the unchanged files.
pub fn context_salted_stub_ids(
    stored_nodes: &[Value],
    stored_edges: &[Value],
    identity: &dyn Fn(&str) -> Option<String>,
    root: &Path,
    live: &BTreeSet<String>,
) -> BTreeSet<String> {
    salted_stub_holders(stored_nodes, stored_edges, identity, root)
        .into_iter()
        .filter(|(_, files)| !files.is_disjoint(live))
        .map(|(bare, _)| bare)
        .collect()
}
/// `_id_collision_partners` (Graphify 0.9.121, 5867b1f6): corpus files that
/// must be re-extracted together with `targets`. Extraction salts a node id
/// two files both produce into `make_id(<path>, <id>)` only when they are in
/// one batch, so an incremental run that re-extracted one alone gave it the
/// bare id a full build never uses. Partners share a target's file-node id,
/// or hold a salted node whose bare id a target's or deleted file's salted
/// node also carries, repeated until no new file joins. `identity` maps a
/// stored `source_file` to its absolute posix form; `exclude` drops files
/// (semantic documents). Existence goes through `inputs::is_file`.
///
/// A salted sourceless stub needs no partner while another unchanged file
/// holds it: extraction is told the id is taken
/// ([`context_salted_stub_ids`]). Only the last other holder is joined,
/// when a target or deleted file shared the stub with exactly one unchanged
/// file: that file returns to the bare id if it ends up the only one
/// referencing it (Graphify 0.9.127, #5800).
#[allow(clippy::too_many_arguments)]
pub fn id_collision_partners(
    targets: &[PathBuf],
    deleted: &BTreeSet<String>,
    code_files: &[PathBuf],
    stored_nodes: &[Value],
    identity: &dyn Fn(&str) -> Option<String>,
    root: &Path,
    exclude: &dyn Fn(&Path) -> bool,
    stored_edges: &[Value],
) -> Vec<PathBuf> {
    let holders = if stored_edges.is_empty() {
        BTreeMap::new()
    } else {
        salted_stub_holders(stored_nodes, stored_edges, identity, root)
    };
    let key = |p: &Path| {
        crate::detect_ignore::absolute_lexical(p)
            .to_string_lossy()
            .replace('\\', "/")
    };
    let root = crate::detect_ignore::absolute_lexical(root);
    let rel = |p: &str| {
        crate::detect_ignore::absolute_lexical(Path::new(p))
            .strip_prefix(&root)
            .ok()
            .map(Path::to_path_buf)
    };
    let mut corpus: BTreeMap<String, PathBuf> = BTreeMap::new();
    for path in code_files {
        let absolute = crate::detect_ignore::absolute_lexical(path);
        if !exclude(&absolute) && crate::inputs::is_file(&absolute) {
            corpus.insert(key(&absolute), absolute);
        }
    }
    // Salted nodes per stored source: (source identity, bare id).
    let mut salted: Vec<(String, String)> = vec![];
    for node in stored_nodes {
        let (Some(id), Some(source)) = (
            node.get("id").and_then(Value::as_str),
            identity(
                node.get("source_file")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            ),
        ) else {
            continue;
        };
        let Some(r) = rel(&source) else { continue };
        let prefix = format!(
            "{}_",
            crate::ids::make_id([r.to_string_lossy().replace('\\', "/").as_str()])
        );
        if let Some(bare) = id.strip_prefix(&prefix).filter(|b| !b.is_empty()) {
            salted.push((source, bare.to_string()));
        }
    }
    let have = targets.iter().map(|p| key(p)).collect::<BTreeSet<_>>();
    let mut group = have
        .iter()
        .cloned()
        .chain(deleted.iter().cloned())
        .collect::<BTreeSet<_>>();
    let stems = group
        .iter()
        .filter_map(|g| rel(g))
        .map(|r| crate::extract_merge::file_node_id(&r))
        .collect::<BTreeSet<_>>();
    for (k, absolute) in &corpus {
        if rel(&absolute.to_string_lossy())
            .is_some_and(|r| stems.contains(&crate::extract_merge::file_node_id(&r)))
        {
            group.insert(k.clone());
        }
    }
    if !holders.is_empty() {
        let changed = group.clone();
        for files in holders.values() {
            if files.is_disjoint(&changed) {
                continue;
            }
            let others = files
                .iter()
                .filter(|f| !changed.contains(*f) && corpus.contains_key(*f))
                .collect::<Vec<_>>();
            if let [only] = others.as_slice() {
                group.insert((*only).clone());
            }
        }
    }
    loop {
        let bare = salted
            .iter()
            .filter(|(source, _)| group.contains(source))
            .map(|(_, raw)| raw.as_str())
            .collect::<BTreeSet<_>>();
        let joined = salted
            .iter()
            .filter(|(source, raw)| bare.contains(raw.as_str()) && !group.contains(source))
            .map(|(source, _)| source.clone())
            .collect::<BTreeSet<_>>();
        if joined.is_empty() {
            break;
        }
        group.extend(joined);
    }
    group
        .difference(&have)
        .filter_map(|k| corpus.get(k).cloned())
        .collect()
}
pub fn queue_pending(out: &Path, changed: &[PathBuf]) -> Result<()> {
    if changed.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(out).map_err(crate::Error::from)?;
    let lock = open_pending_lock(out).map_err(crate::Error::from)?;
    lock.lock().map_err(crate::Error::from)?;
    let mut f = open_marker_to_append(&out.join(".pending_changes")).map_err(crate::Error::from)?;
    f.write_all(
        changed
            .iter()
            .map(|p| format!("{}\n", p.display()))
            .collect::<String>()
            .as_bytes(),
    )
    .map_err(crate::Error::from)
}
pub fn drain_pending(out: &Path) -> Vec<PathBuf> {
    if !out.is_dir() {
        return vec![];
    }
    let Ok(lock) = open_pending_lock(out) else {
        return vec![];
    };
    if lock.lock().is_err() {
        return vec![];
    }
    let path = out.join(".pending_changes");
    let Ok(s) = crate::fsutil::read_text_no_follow(&path) else {
        return vec![];
    };
    let _ = fs::remove_file(path);
    let mut seen = BTreeSet::new();
    s.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && seen.insert(s.to_string()))
        .map(PathBuf::from)
        .collect()
}
/// The marker a full-corpus rebuild request leaves when it cannot run.
const PENDING_FULL_FILENAME: &str = ".pending_full";
/// `_queue_pending_full` (0.9.87, #4274): record that a full-corpus rebuild
/// was requested but could not run. Full requests have no path list for
/// `.pending_changes`, so they leave a marker the lock holder consumes.
pub fn queue_pending_full(out: &Path) -> Result<()> {
    fs::create_dir_all(out).map_err(crate::Error::from)?;
    open_marker_to_append(&out.join(PENDING_FULL_FILENAME))
        .map(drop)
        .map_err(crate::Error::from)
}
/// `_drain_pending_full`: consume the full-rebuild marker; true when one
/// was queued.
pub fn drain_pending_full(out: &Path) -> bool {
    fs::remove_file(out.join(PENDING_FULL_FILENAME)).is_ok()
}
/// The marker a derived incremental request leaves when it cannot run.
const PENDING_INCREMENTAL_FILENAME: &str = ".pending_incremental";
/// `_queue_pending_incremental` (Graphify 0.9.102): an incremental request
/// names no paths (it derives its change set from the manifest inside the
/// lock), and `.pending_full` would upgrade the holder that drains it to a
/// full rebuild; this marker asks for an incremental pass.
pub fn queue_pending_incremental(out: &Path) -> Result<()> {
    fs::create_dir_all(out).map_err(crate::Error::from)?;
    open_marker_to_append(&out.join(PENDING_INCREMENTAL_FILENAME))
        .map(drop)
        .map_err(crate::Error::from)
}
/// `_drain_pending_incremental`: consume the incremental marker; true when
/// one was queued.
pub fn drain_pending_incremental(out: &Path) -> bool {
    fs::remove_file(out.join(PENDING_INCREMENTAL_FILENAME)).is_ok()
}
pub fn merge_changed(groups: &[Vec<PathBuf>]) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    groups
        .iter()
        .flatten()
        .filter(|p| seen.insert((*p).clone()))
        .cloned()
        .collect()
}
pub fn read_config(out: &Path) -> Value {
    // The output folder can come with the repository: its config is not
    // read through a link to another machine (GHSA-g6c9-j4vm-mwq4); a
    // folder the user chose on a share is read there.
    crate::fsutil::read_chosen(&out.join(".graphicle_build.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .filter(Value::is_object)
        .unwrap_or(json!({}))
}
pub fn write_config(out: &Path, excludes: &[String], gitignore: Option<bool>) {
    if excludes.is_empty() && gitignore.is_none() {
        return;
    }
    let mut config = read_config(out);
    if !excludes.is_empty() {
        config["excludes"] = json!(excludes);
    }
    if let Some(b) = gitignore {
        config["gitignore"] = json!(b);
    }
    write_build_config(out, &config);
}
/// Save `.graphicle_build.json`, unless a symbolic link is at its name (one
/// the repository shipped): the atomic write would replace what it names.
fn write_build_config(out: &Path, config: &Value) {
    let _ = fs::create_dir_all(out);
    let path = out.join(".graphicle_build.json");
    if !crate::fsutil::is_link(&path) {
        let _ = paths::write_output_json(&path, config, None, false);
    }
}
pub fn build_excludes(out: &Path) -> Vec<String> {
    items(&read_config(out), "excludes")
        .iter()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}
pub fn build_gitignore(out: &Path) -> bool {
    read_config(out)["gitignore"].as_bool().unwrap_or(true)
}
/// `extract --docs` / `--routes` was used for this output: `update` and
/// `watch` keep doing it (opt-in, beyond the upstream port).
pub fn build_flag(out: &Path, key: &str) -> bool {
    read_config(out)[key].as_bool().unwrap_or(false)
}
pub fn build_docs(out: &Path) -> bool {
    build_flag(out, "docs")
}
pub fn write_flag_config(out: &Path, key: &str) {
    set_flag_config(out, key, true)
}
/// Record `key` as `value` in the build configuration.
pub fn set_flag_config(out: &Path, key: &str, value: bool) {
    let mut config = read_config(out);
    config[key] = json!(value);
    write_build_config(out, &config);
}
pub struct RebuildLock {
    file: Option<File>,
    path: PathBuf,
}
/// Graphify's `_rebuild_lock` on Windows, where byte-range locks are
/// mandatory: lock one byte at offset 4096 so other processes can still read
/// the PID at byte 0.
#[cfg(windows)]
const WINDOWS_LOCK_OFFSET: u64 = 4096;
impl RebuildLock {
    pub fn acquire(out: &Path, blocking: bool) -> Result<Option<Self>> {
        fs::create_dir_all(out).map_err(crate::Error::from)?;
        let path = out.join(".rebuild.lock");
        // A symbolic link at the lock's name (a repository can commit one) is
        // removed and a regular file created in its place, and the open never
        // follows a link (O_NOFOLLOW) should one appear meanwhile, so the PID
        // write below never truncates the file a link names. A deliberate
        // difference: upstream opens the name with "a+" and truncates it.
        // On Windows a junction there is removed as the folder link it is,
        // and the open does not follow a link either (it opens the link
        // itself and refuses it).
        let open = || {
            let link_meta = fs::symlink_metadata(&path).ok();
            if crate::fsutil::is_link(&path)
                || link_meta
                    .as_ref()
                    .is_some_and(|m| m.file_type().is_symlink())
            {
                fs::remove_file(&path)
                    .or_else(|error| {
                        if cfg!(windows) {
                            fs::remove_dir(&path)
                        } else {
                            Err(error)
                        }
                    })
                    .map_err(crate::Error::from)?;
            }
            let mut options = OpenOptions::new();
            options.create(true).read(true).write(true).truncate(false);
            crate::fsutil::open_write_no_follow(&path, &options).map_err(crate::Error::from)
        };
        #[cfg_attr(windows, allow(unused_mut))]
        let mut f = open()?;
        #[cfg(windows)]
        while !crate::win::try_lock_range(&f, WINDOWS_LOCK_OFFSET, 1).map_err(crate::Error::from)? {
            if !blocking {
                return Ok(None);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        #[cfg(not(windows))]
        {
            let lock = |f: &File| -> Result<bool> {
                if blocking {
                    f.lock().map_err(crate::Error::from)?;
                    return Ok(true);
                }
                match f.try_lock() {
                    Ok(()) => Ok(true),
                    Err(std::fs::TryLockError::WouldBlock) => Ok(false),
                    Err(e) => Err(e.into()),
                }
            };
            if !lock(&f)? {
                return Ok(None);
            }
            // flock locks the open file's inode, not the path (Graphify
            // #4273): the holder unlinks the path on release, so a waiter that
            // was parked in flock() can wake holding an orphaned inode while a
            // later caller locks a fresh file at the path. Keep the lock only
            // when the locked file is still the one at the path; otherwise
            // retry against the current path, and give up after 100 rounds.
            let mut confirmed = false;
            for _ in 0..100 {
                if same_file(&f, &path) {
                    confirmed = true;
                    break;
                }
                let _ = f.unlock();
                f = open()?;
                if !lock(&f)? {
                    return Ok(None);
                }
            }
            if !confirmed {
                let _ = f.unlock();
                return Ok(None);
            }
        }
        let _ = f.set_len(0);
        let _ = writeln!(f, "{}", std::process::id());
        Ok(Some(Self {
            file: Some(f),
            path,
        }))
    }
}
/// Whether the open `file` is the file now at `path` (same device and inode).
#[cfg(not(windows))]
fn same_file(file: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (file.metadata(), fs::symlink_metadata(path)) {
        (Ok(a), Ok(b)) => !b.file_type().is_symlink() && a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}
/// The holder removes the lock file on release, so a poller waiting for its
/// absence unblocks promptly (Graphify #4273). With flock the path is unlinked
/// before the unlock: a waiter wakes only at the unlock, so its same-file
/// check then sees the path gone.
impl Drop for RebuildLock {
    fn drop(&mut self) {
        #[cfg(not(windows))]
        {
            if let Some(file) = &self.file {
                if same_file(file, &self.path) {
                    let _ = fs::remove_file(&self.path);
                }
                let _ = file.unlock();
            }
        }
        #[cfg(windows)]
        {
            if let Some(file) = &self.file {
                crate::win::unlock_range(file, WINDOWS_LOCK_OFFSET, 1);
            }
            drop(self.file.take());
            if fs::symlink_metadata(&self.path).is_ok_and(|m| m.is_file()) {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}
pub fn node_communities(data: &Value) -> BTreeMap<String, i64> {
    communities_by_id(
        items_ref(data, "nodes")
            .iter()
            .map(|n| (&n["id"], &n["community"])),
    )
}
/// [`node_communities`] of each node's `id` and `community` (`Null` where
/// the record has none, or is not an object).
fn communities_by_id<'a>(
    nodes: impl Iterator<Item = (&'a Value, &'a Value)>,
) -> BTreeMap<String, i64> {
    nodes
        .filter_map(|(id, community)| {
            if id.is_null() {
                return None;
            }
            let cid = community
                .as_i64()
                .or_else(|| community.as_str()?.parse().ok())?;
            Some((
                if let Some(s) = id.as_str() {
                    s.into()
                } else {
                    id.to_string()
                },
                cid,
            ))
        })
        .collect()
}
fn sort_array(data: &mut Value, key: &str) {
    if let Some(a) = data.get_mut(key).and_then(Value::as_array_mut) {
        a.sort_by_cached_key(crate::extract_normalize::canonical_bytes);
    }
}
pub fn canonical_graph(data: &Value, topology: bool) -> Value {
    crate::extract_normalize::canonical(&canonical_prepared(data.clone(), topology))
}
/// Canonical comparison key: `canonical_graph(a, t) == canonical_graph(b, t)`
/// holds exactly when the keys are equal, but the key is produced without
/// building the intermediate sorted maps.
pub fn canonical_graph_key(data: &Value, topology: bool) -> Vec<u8> {
    let Value::Object(top) = data else {
        return canonical_graph_key_owned(data.clone(), topology);
    };
    // Encoded from the borrowed graph: the fields `prepared_fields` drops or
    // rewrites are skipped or substituted per record, so no copy of a graph
    // (hundreds of MB for a large one) is made to compare it.
    let workers = crate::par::workers(None);
    let directed = json!(data["directed"].as_bool().unwrap_or(false));
    let mut keys = top
        .keys()
        .map(String::as_str)
        .filter(|k| *k != "built_at_commit")
        .collect::<Vec<_>>();
    if !topology {
        keys.extend(IMPLIED_KEYS.into_iter().filter(|k| !top.contains_key(*k)));
    }
    keys.sort_unstable();
    let mut out = Vec::with_capacity(1 << 16);
    let graph_meta = topology_graph_metadata(data, topology);
    out.push(b'{');
    for (i, k) in keys.into_iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        serde_json::to_writer(&mut out, k).expect("string serializes");
        out.push(b':');
        if !topology && k == "directed" {
            crate::extract_normalize::write_canonical(&directed, None, &mut out);
            continue;
        }
        match top.get(k).unwrap_or(&NO_RECORDS) {
            Value::Array(items) if SORTED_ARRAYS.contains(&k) => {
                let rewritten = topology && matches!(k, "nodes" | "links" | "edges");
                let mut encoded = crate::par::map(items, workers, |item| {
                    if rewritten {
                        prepared_record(item, k == "nodes")
                    } else {
                        Some(crate::extract_normalize::canonical_bytes(item))
                    }
                })
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
                encoded.sort_unstable();
                out.push(b'[');
                for (j, e) in encoded.iter().enumerate() {
                    if j > 0 {
                        out.push(b',');
                    }
                    out.extend_from_slice(e);
                }
                out.push(b']');
            }
            other => crate::extract_normalize::write_canonical(
                graph_meta
                    .as_ref()
                    .filter(|_| k == "graph")
                    .unwrap_or(other),
                None,
                &mut out,
            ),
        }
    }
    out.push(b'}');
    out
}
/// The stored `graph` object as the topology comparison reads it (0.9.79,
/// #4167): without the format/version provenance (`schema_version`, the
/// writer's version) that a candidate built fresh from the graph never
/// carries. `None` when nothing is dropped.
fn topology_graph_metadata(data: &Value, topology: bool) -> Option<Value> {
    if !topology {
        return None;
    }
    without_version_keys(data.get("graph")?)
}
/// A `graph` object without its [`GRAPH_VERSION_KEYS`]; `None` when it is
/// not an object or has none of them.
fn without_version_keys(graph: &Value) -> Option<Value> {
    let meta = graph.as_object()?;
    if !GRAPH_VERSION_KEYS.iter().any(|k| meta.contains_key(*k)) {
        return None;
    }
    let mut meta = meta.clone();
    for key in GRAPH_VERSION_KEYS {
        meta.shift_remove(key);
    }
    Some(Value::Object(meta))
}
/// `graph.schema_version` and the writer stamp: the engine's
/// `graphicle_version`, and `graphify_version` in a graph.json the upstream
/// tool wrote (upstream drops its own key).
const GRAPH_VERSION_KEYS: [&str; 3] = [
    "schema_version",
    crate::export::GRAPH_VERSION_KEY,
    "graphify_version",
];
/// SHA-256 standing in for [`canonical_graph_key`]: two graphs have equal
/// digests exactly when their keys are equal (up to a SHA-256 collision). The
/// records of each sorted array are hashed one by one and their digests
/// sorted, so no key (hundreds of MB for a large graph) is ever built.
pub fn canonical_graph_digest(data: &Value, topology: bool) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let Value::Object(top) = data else {
        let mut h = Sha256::new();
        h.update(canonical_graph_key_owned(data.clone(), topology));
        return h.finalize().into();
    };
    let workers = crate::par::workers(None);
    let directed = json!(data["directed"].as_bool().unwrap_or(false));
    let mut keys = top
        .keys()
        .map(String::as_str)
        .filter(|k| *k != "built_at_commit")
        .collect::<Vec<_>>();
    if !topology {
        keys.extend(IMPLIED_KEYS.into_iter().filter(|k| !top.contains_key(*k)));
    }
    keys.sort_unstable();
    let graph_meta = topology_graph_metadata(data, topology);
    digest_entries(keys.into_iter().map(|k| {
        let entry = if !topology && k == "directed" {
            DigestEntry::Value(&directed)
        } else {
            match top.get(k).unwrap_or(&NO_RECORDS) {
                Value::Array(items) if SORTED_ARRAYS.contains(&k) => {
                    let rewritten = topology && matches!(k, "nodes" | "links" | "edges");
                    DigestEntry::Records(record_digests(
                        items,
                        workers,
                        rewritten.then_some(k == "nodes"),
                    ))
                }
                other => DigestEntry::Value(
                    graph_meta
                        .as_ref()
                        .filter(|_| k == "graph")
                        .unwrap_or(other),
                ),
            }
        };
        (k, entry)
    }))
}
/// One top-level entry of a graph document as [`canonical_graph_digest`]
/// hashes it: the record digests of a sorted array (in any order), or a
/// value written canonically.
enum DigestEntry<'a> {
    Records(Vec<[u8; 32]>),
    Value(&'a Value),
}
/// The digest of a document's entries, given in sorted key order: the
/// object's canonical text with each sorted array's records replaced by
/// their sorted SHA-256 digests.
fn digest_entries<'a>(entries: impl IntoIterator<Item = (&'a str, DigestEntry<'a>)>) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    let mut bytes = Vec::new();
    h.update(b"{");
    for (i, (k, entry)) in entries.into_iter().enumerate() {
        if i > 0 {
            h.update(b",");
        }
        bytes.clear();
        serde_json::to_writer(&mut bytes, k).expect("string serializes");
        bytes.push(b':');
        h.update(&bytes);
        match entry {
            DigestEntry::Records(mut digests) => {
                digests.sort_unstable();
                h.update(b"[");
                for (j, d) in digests.iter().enumerate() {
                    if j > 0 {
                        h.update(b",");
                    }
                    h.update(d);
                }
                h.update(b"]");
            }
            DigestEntry::Value(value) => {
                bytes.clear();
                crate::extract_normalize::write_canonical(value, None, &mut bytes);
                h.update(&bytes);
            }
        }
    }
    h.update(b"}");
    h.finalize().into()
}
/// The SHA-256 of each record's canonical bytes, on `workers` threads.
/// `prepared` is `Some(node)` for the nodes or edges of a topology
/// comparison ([`prepared_record`], which skips non-objects).
fn record_digests(items: &[Value], workers: usize, prepared: Option<bool>) -> Vec<[u8; 32]> {
    use sha2::{Digest, Sha256};
    crate::par::map(items, workers, |item| {
        let encoded = match prepared {
            Some(node) => prepared_record(item, node),
            None => Some(crate::extract_normalize::canonical_bytes(item)),
        };
        encoded.map(|e| <[u8; 32]>::from(Sha256::digest(&e)))
    })
    .into_iter()
    .flatten()
    .collect()
}
/// [`canonical_graph_digest`] with `topology` of the graph's node-link
/// document as a rebuild compares it (`to_node_link("links")` plus its
/// `hyperedges` attribute, or an empty list), made one record at a time:
/// the document itself, as large as the graph, is never built.
fn graph_topology_digest(graph: &crate::graph::Graph) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let workers = crate::par::workers(None);
    let digest = |record: &Value, node: bool| {
        prepared_record(record, node).map(|e| <[u8; 32]>::from(Sha256::digest(&e)))
    };
    let indices = (0..graph.nodes.len()).collect::<Vec<_>>();
    let nodes = crate::par::map(&indices, workers, |i| {
        digest(&graph.node_link_node(*i), true)
    })
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    drop(indices);
    let edges = graph.iter_edges().collect::<Vec<_>>();
    let links = crate::par::map(&edges, workers, |(u, v, edge)| {
        digest(&graph.node_link_edge(*u, *v, edge), false)
    })
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    drop(edges);
    let directed = Value::Bool(graph.directed);
    let multigraph = Value::Bool(graph.multigraph);
    let empty = json!([]);
    let hyperedges = match graph.attributes.get("hyperedges").unwrap_or(&empty) {
        Value::Array(items) => DigestEntry::Records(record_digests(items, workers, None)),
        other => DigestEntry::Value(other),
    };
    let meta = without_version_keys(&graph.attributes);
    digest_entries([
        ("directed", DigestEntry::Value(&directed)),
        (
            "graph",
            DigestEntry::Value(meta.as_ref().unwrap_or(&graph.attributes)),
        ),
        ("hyperedges", hyperedges),
        ("links", DigestEntry::Records(links)),
        ("multigraph", DigestEntry::Value(&multigraph)),
        ("nodes", DigestEntry::Records(nodes)),
    ])
}
/// Canonical bytes of one topology node or edge as `prepared_fields` leaves
/// it (`None` for the non-objects it drops): a node without its community
/// fields; an edge without `_src`/`_tgt`/`confidence_score`, with `source` and
/// `target` taken from `_src`/`_tgt` when both are set.
fn prepared_record(item: &Value, node: bool) -> Option<Vec<u8>> {
    let Value::Object(o) = item else {
        return None;
    };
    let (drop, set): (&[&str], Vec<(&str, &Value)>) = if node {
        (&["community", "community_name", "norm_label"], vec![])
    } else {
        let set = match (o.get("_src"), o.get("_tgt")) {
            (Some(a), Some(b)) if !a.is_null() && !b.is_null() => {
                vec![("source", a), ("target", b)]
            }
            _ => vec![],
        };
        (&["_src", "_tgt", "confidence_score"], set)
    };
    let mut keys = o
        .keys()
        .map(String::as_str)
        .filter(|k| !drop.contains(k) && !set.iter().any(|(s, _)| s == k))
        .collect::<Vec<_>>();
    keys.extend(set.iter().map(|(k, _)| *k));
    keys.sort_unstable();
    let mut out = Vec::with_capacity(256);
    out.push(b'{');
    for (i, k) in keys.into_iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        serde_json::to_writer(&mut out, k).expect("string serializes");
        out.push(b':');
        let value = set.iter().find(|(s, _)| *s == k).map_or(&o[k], |(_, v)| *v);
        crate::extract_normalize::write_canonical(value, None, &mut out);
    }
    out.push(b'}');
    Some(out)
}
/// `canonical_graph_key` of a graph the caller no longer needs: no copy.
pub fn canonical_graph_key_owned(data: Value, topology: bool) -> Vec<u8> {
    crate::extract_normalize::canonical_bytes_sorting(
        &prepared_fields(data, topology),
        &SORTED_ARRAYS,
        crate::par::workers(None),
    )
}
/// The arrays `canonical_prepared` sorts; element order within them is not
/// part of a graph's identity.
const SORTED_ARRAYS: [&str; 4] = ["nodes", "links", "edges", "hyperedges"];
/// The top-level keys the exact comparison reads even when a graph has none:
/// `directed` is false, and an older graph left empty `hyperedges` out
/// (Graphify 0.9.133, #6177). An explicit value that is no list still
/// differs from an empty one.
const IMPLIED_KEYS: [&str; 2] = ["directed", "hyperedges"];
static NO_RECORDS: Value = Value::Array(Vec::new());
fn canonical_prepared(data: Value, topology: bool) -> Value {
    let mut data = prepared_fields(data, topology);
    for k in SORTED_ARRAYS {
        sort_array(&mut data, k);
    }
    data
}
/// `canonical_prepared` before its sorting: the fields that are not part of
/// the compared identity removed.
fn prepared_fields(mut data: Value, topology: bool) -> Value {
    if let Some(o) = data.as_object_mut() {
        o.shift_remove("built_at_commit");
    }
    if !topology {
        data["directed"] = json!(data["directed"].as_bool().unwrap_or(false));
        if data.get("hyperedges").is_none() {
            data["hyperedges"] = json!([]);
        }
    }
    if let Some(meta) = topology_graph_metadata(&data, topology) {
        data["graph"] = meta;
    }
    if topology {
        if let Some(ns) = data.get_mut("nodes").and_then(Value::as_array_mut) {
            ns.retain(Value::is_object);
            for n in ns {
                for k in ["community", "community_name", "norm_label"] {
                    n.as_object_mut().unwrap().shift_remove(k);
                }
            }
        }
        for key in ["links", "edges"] {
            if let Some(es) = data.get_mut(key).and_then(Value::as_array_mut) {
                es.retain(Value::is_object);
                for e in es {
                    let o = e.as_object_mut().unwrap();
                    let a = o.shift_remove("_src");
                    let b = o.shift_remove("_tgt");
                    if let (Some(a), Some(b)) = (a, b)
                        && !a.is_null()
                        && !b.is_null()
                    {
                        o.insert("source".into(), a);
                        o.insert("target".into(), b);
                    }
                    o.shift_remove("confidence_score");
                }
            }
        }
    }
    data
}
#[allow(clippy::too_many_arguments)]
pub fn check_shrink(
    force: bool,
    old: &Value,
    new: &Value,
    deletions: bool,
    rebuilt: Option<&BTreeSet<String>>,
    failed: &BTreeSet<String>,
    deleted: &BTreeSet<String>,
    messages: &mut Vec<String>,
) -> bool {
    check_shrink_with(
        force,
        &ShrinkBase::of(old),
        new,
        deletions,
        rebuilt,
        failed,
        deleted,
        messages,
    )
}
/// What [`check_shrink`] reads from the stored graph: whether it is empty,
/// each node's id (as JSON text) and source file, and the stored records the
/// saved-semantic-node check reads (see [`ShrinkBase::of`]).
#[derive(Default)]
pub struct ShrinkBase {
    empty: bool,
    nodes: Vec<(String, String)>,
    saved: Vec<Value>,
}
impl ShrinkBase {
    /// `saved` keeps, in stored order, every semantic node and every node a
    /// semantic id can be renamed onto (its stem rewrite, a `_doc` twin), so
    /// [`build::lost_saved_semantic_nodes`] reads exactly what it would read
    /// from the whole stored graph.
    pub fn of(old: &Value) -> Self {
        let stored: &[Value] = old["nodes"].as_array().map_or(&[], Vec::as_slice);
        let semantic = stored
            .iter()
            .filter(|n| n.is_object() && !build::is_ast_tier(n))
            .cloned()
            .collect::<Vec<_>>();
        let mut targets = semantic
            .iter()
            .map(|n| text(n, "id"))
            .collect::<BTreeSet<_>>();
        targets.extend(build::semantic_id_remap(&semantic, None).into_values());
        ShrinkBase {
            empty: old.as_object().is_none_or(|o| o.is_empty()),
            nodes: stored
                .iter()
                .map(|n| (n["id"].to_string(), text(n, "source_file")))
                .collect(),
            saved: stored
                .iter()
                .filter(|n| {
                    n.is_object()
                        && (!build::is_ast_tier(n) || {
                            let id = text(n, "id");
                            id.ends_with("_doc") || targets.contains(&id)
                        })
                })
                .cloned()
                .collect(),
        }
    }
}
/// `_check_shrink`: whether a candidate graph may replace the stored one.
/// A saved semantic node missing from the candidate refuses the write even
/// when the candidate is larger (0.9.87, #2229), unless its file is one of
/// `deleted` (the removed files, not the rebuilt ones). A net shrink is
/// allowed when every lost node belongs to a rebuilt file that did not fail.
#[allow(clippy::too_many_arguments)]
pub fn check_shrink_with(
    force: bool,
    old: &ShrinkBase,
    new: &Value,
    deletions: bool,
    rebuilt: Option<&BTreeSet<String>>,
    failed: &BTreeSet<String>,
    deleted: &BTreeSet<String>,
    messages: &mut Vec<String>,
) -> bool {
    let after = items_ref(new, "nodes");
    shrink_allowed(
        force,
        old,
        ShrinkCandidate {
            nodes: after.len(),
            lost: &|deleted| {
                // Only a saved semantic node can be lost: without one, the
                // check (which indexes every new node) has nothing to find.
                if has_saved_semantic(old) {
                    build::lost_saved_semantic_nodes(&old.saved, after, deleted)
                } else {
                    vec![]
                }
            },
            ids: &|| after.iter().map(|n| n["id"].to_string()).collect(),
            stripped: &|| {
                if has_saved_semantic(old) {
                    stripped_semantic_provenance(&old.saved, after)
                } else {
                    vec![]
                }
            },
        },
        deletions,
        rebuilt,
        failed,
        deleted,
        messages,
    )
}
/// Whether the stored graph had a saved semantic node, the only kind the
/// shrink check can find lost.
fn has_saved_semantic(old: &ShrinkBase) -> bool {
    old.saved
        .iter()
        .any(|n| n.is_object() && !build::is_ast_tier(n))
}
/// What [`shrink_allowed`] reads of a candidate graph: its node count, the
/// saved semantic nodes it lost (given the deleted sources), and every
/// node's `id` as JSON text.
struct ShrinkCandidate<'a> {
    nodes: usize,
    lost: &'a dyn Fn(&[String]) -> Vec<Value>,
    ids: &'a dyn Fn() -> BTreeSet<String>,
    /// Ids of saved, independently evidenced semantic nodes still present
    /// whose provenance fields the candidate emptied.
    stripped: &'a dyn Fn() -> Vec<String>,
}
/// The provenance half of `_check_shrink` (Graphify 0.9.101, #4896): a saved
/// semantic node with independent evidence whose id survives but whose
/// rationale, source URL, author, contributor, capture time or metadata the
/// candidate emptied (an AST extractor minted the same id) is lost data.
fn stripped_semantic_provenance(saved: &[Value], new: &[Value]) -> Vec<String> {
    let protected = saved
        .iter()
        .filter(|n| {
            !build::is_ast_tier(n)
                && n.as_object()
                    .is_some_and(crate::build_normalize::has_independent_semantic_evidence)
        })
        .collect::<Vec<_>>();
    if protected.is_empty() {
        return vec![];
    }
    let by_id: std::collections::HashMap<&str, &Value> = new
        .iter()
        .filter_map(|n| Some((n.get("id")?.as_str()?, n)))
        .collect();
    let empty = |v: Option<&Value>| match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty(),
        Some(Value::Array(a)) => a.is_empty(),
        Some(Value::Object(o)) => o.is_empty(),
        Some(_) => false,
    };
    const FIELDS: [&str; 6] = [
        "rationale",
        "source_url",
        "author",
        "contributor",
        "captured_at",
        "metadata",
    ];
    protected
        .into_iter()
        .filter(|old| {
            let Some(fresh) = old
                .get("id")
                .and_then(Value::as_str)
                .and_then(|id| by_id.get(id))
            else {
                return false; // a missing id is the lost-node check's
            };
            FIELDS
                .iter()
                .any(|f| !empty(old.get(*f)) && empty(fresh.get(*f)))
        })
        .map(|old| crate::python_compat::string(old.get("id").unwrap_or(&Value::Null)))
        .collect()
}
/// [`check_shrink_with`] over what it reads of the candidate.
#[allow(clippy::too_many_arguments)]
fn shrink_allowed(
    force: bool,
    old: &ShrinkBase,
    new: ShrinkCandidate<'_>,
    deletions: bool,
    rebuilt: Option<&BTreeSet<String>>,
    failed: &BTreeSet<String>,
    deleted: &BTreeSet<String>,
    messages: &mut Vec<String>,
) -> bool {
    if force || old.empty || deletions && rebuilt.is_none() {
        return true;
    }
    let deleted = deleted.iter().cloned().collect::<Vec<_>>();
    let missing = (new.lost)(&deleted);
    if !missing.is_empty() {
        let ids = missing
            .iter()
            .map(|n| crate::python_compat::string(n.get("id").unwrap_or(&Value::Null)))
            .collect::<Vec<_>>()
            .join(", ");
        messages.push(format!(
            "[graphicle] WARNING: Refusing to overwrite — saved semantic node(s) are missing from the new graph: {ids}."
        ));
        if new.nodes < old.nodes.len() {
            messages.push(shrink_warning(new.nodes, old.nodes.len()));
        }
        return false;
    }
    let stripped = (new.stripped)();
    if !stripped.is_empty() {
        messages.push(format!(
            "[graphicle] WARNING: Refusing to overwrite — saved semantic provenance field(s) stripped from {} node(s): {}.",
            stripped.len(),
            stripped.iter().take(10).cloned().collect::<Vec<_>>().join(", ")
        ));
        return false;
    }
    if new.nodes >= old.nodes.len() {
        return true;
    }
    if let Some(rebuilt) = rebuilt {
        let ids = (new.ids)();
        if old
            .nodes
            .iter()
            .filter(|(id, _)| !ids.contains(id))
            .all(|(_, sf)| {
                let normalized = norm(sf, None);
                (sf.is_empty() || !failed.contains(&normalized))
                    && (sf.is_empty() || rebuilt.contains(sf) || rebuilt.contains(&normalized))
            })
        {
            return true;
        }
    }
    messages.push(shrink_warning(new.nodes, old.nodes.len()));
    false
}
fn shrink_warning(new: usize, old: usize) -> String {
    format!(
        "[graphicle] WARNING: new graph has {new} nodes but existing graph.json has {old}. Refusing to overwrite — you may be missing chunk files from a previous session. Pass --force to override."
    )
}
/// The error a refused write returns: the guard's warnings.
fn refused(messages: &[String]) -> crate::Error {
    let text = messages.join("\n");
    if text.is_empty() {
        "Refusing to overwrite a smaller graph with unaccounted lost sources; pass --force to override.".into()
    } else {
        text.into()
    }
}
/// What a rebuild reads from the stored graph once the new graph is built.
struct StoredGraph {
    directed: bool,
    /// [`canonical_graph_digest`] with and without `topology`.
    topology: [u8; 32],
    full: [u8; 32],
    communities: BTreeMap<String, i64>,
    shrink: ShrinkBase,
}
impl StoredGraph {
    fn of(existing: &Value) -> Self {
        StoredGraph {
            directed: existing["directed"].as_bool().unwrap_or(false),
            topology: canonical_graph_digest(existing, true),
            full: canonical_graph_digest(existing, false),
            communities: node_communities(existing),
            shrink: ShrinkBase::of(existing),
        }
    }
}
pub fn report_for_compare(report: &str) -> String {
    static COMMIT_LINE_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?m)^- Built from commit: `[^`]+`\n?").unwrap()
    });
    COMMIT_LINE_RE.replace_all(report, "").into_owned()
}
/// [`reconcile_html`] of the graph stored at `graph_path`, read only when the
/// HTML actually has to be rendered (it is stale or missing).
fn reconcile_stored_html(
    out: &Path,
    graph_path: &Path,
    messages: &mut Vec<String>,
) -> Option<String> {
    let limit = crate::exporters::html::viz_node_limit();
    let current = out.join("graph.html").exists()
        && !out.join(crate::exporters::html::HTML_STALE_MARKER).exists();
    if limit > 0 && current {
        return None;
    }
    let data = if limit > 0 {
        read_graph(graph_path).ok()?
    } else {
        json!({})
    };
    reconcile_html_owned(out, data, messages)
}
pub fn reconcile_html(out: &Path, data: &Value, messages: &mut Vec<String>) -> Option<String> {
    reconcile_html_with(out, HtmlSource::Borrowed(data), messages)
}
/// [`reconcile_html`] of a graph document the caller no longer needs: its
/// records move into the rendered graph instead of being copied.
pub fn reconcile_html_owned(out: &Path, data: Value, messages: &mut Vec<String>) -> Option<String> {
    reconcile_html_with(out, HtmlSource::Owned(data), messages)
}
enum HtmlSource<'a> {
    Borrowed(&'a Value),
    Owned(Value),
    /// The graph stored at `path`, whose nodes' facts were already read: it
    /// is loaded from the file only to render.
    Stored {
        path: &'a Path,
        nodes: Vec<NodeFacts>,
        edges_key: &'static str,
    },
}
fn reconcile_html_with(
    out: &Path,
    source: HtmlSource<'_>,
    messages: &mut Vec<String>,
) -> Option<String> {
    let target = out.join("graph.html");
    let marker = out.join(crate::exporters::html::HTML_STALE_MARKER);
    let limit = crate::exporters::html::viz_node_limit();
    if limit <= 0 {
        let changed = target.exists() || marker.exists();
        let _ = fs::remove_file(target);
        let _ = fs::remove_file(marker);
        return changed.then(|| "removed".into());
    }
    if target.exists() && !marker.exists() {
        return None;
    }
    let (communities, labels) = match &source {
        HtmlSource::Borrowed(data) => html_groups(items_ref(data, "nodes"), record_view),
        HtmlSource::Owned(data) => html_groups(items_ref(data, "nodes"), record_view),
        HtmlSource::Stored { nodes, .. } => html_groups(nodes, NodeFacts::view),
    };
    // A graph above the limit renders as the aggregated view, one node per
    // community, which is itself refused above the limit: say so without
    // loading the whole graph first (6 s on a 437K-node graph). Same message
    // and outcome as the render's own refusal.
    let node_count = match &source {
        HtmlSource::Borrowed(data) => items_ref(data, "nodes").len(),
        HtmlSource::Owned(data) => items_ref(data, "nodes").len(),
        HtmlSource::Stored { nodes, .. } => nodes.len(),
    };
    if node_count as i64 > limit && communities.len() as i64 > limit {
        messages.push(format!(
            "graph.html regeneration will be retried: {}",
            crate::exporters::html::too_large(communities.len(), limit)
        ));
        return None;
    }
    let render = || -> Result<bool> {
        let g = match source {
            HtmlSource::Borrowed(data) => paths::load_node_link_graph(data)?,
            HtmlSource::Owned(data) => paths::load_node_link_graph_owned(data)?,
            HtmlSource::Stored {
                path,
                nodes,
                edges_key,
            } => {
                let aggregated = nodes.len() as i64 > limit;
                drop(nodes);
                load_stored_graph(path, edges_key, aggregated.then_some(limit))?
            }
        };
        let mut d = build::Diagnostics::default();
        crate::exporters::html::to_html(
            &g,
            &communities,
            &target,
            &crate::exporters::html::HtmlOptions {
                community_labels: labels,
                node_limit: Some(limit),
                ..Default::default()
            },
            &mut d,
        )
    };
    match render() {
        Ok(true) if target.exists() => {
            let _ = fs::remove_file(marker);
            Some("rendered".into())
        }
        Ok(_) => None,
        Err(e) => {
            messages.push(format!("graph.html regeneration will be retried: {e}"));
            None
        }
    }
}
/// The communities (each with its member ids) and the community labels the
/// HTML renders.
type HtmlGroups = (Vec<(i64, Vec<Value>)>, BTreeMap<i64, Value>);
/// A node record's `id`, `community` and `community_name`, as
/// [`html_groups`] reads them.
fn record_view(node: &Value) -> [&Value; 3] {
    [&node["id"], &node["community"], &node["community_name"]]
}
/// The communities and labels [`reconcile_html`] renders, from each node's
/// `id`, `community` and `community_name` (`view`). Upstream groups the
/// members by iterating its node -> community dict, so communities (and the
/// aggregated view's community nodes) come in the order of their first
/// member in graph.json, each node id once.
fn html_groups<T>(nodes: &[T], view: impl Fn(&T) -> [&Value; 3]) -> HtmlGroups {
    let cids = communities_by_id(nodes.iter().map(|n| {
        let [id, community, _] = view(n);
        (id, community)
    }));
    let mut communities: Vec<(i64, Vec<Value>)> = Vec::new();
    let mut slots = std::collections::HashMap::<i64, usize>::new();
    let mut members_seen = std::collections::HashSet::new();
    let mut labels = BTreeMap::new();
    for n in nodes {
        let [node_id, _, name] = view(n);
        let id = node_id.as_str().unwrap_or("").to_string();
        if let Some(cid) = cids.get(&id) {
            if members_seen.insert(id) {
                let slot = *slots.entry(*cid).or_insert_with(|| {
                    communities.push((*cid, Vec::new()));
                    communities.len() - 1
                });
                communities[slot].1.push(node_id.clone());
            }
            if name.as_str().is_some_and(|s| !s.is_empty()) {
                labels.entry(*cid).or_insert(name.clone());
            }
        }
    }
    (communities, labels)
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RebuildOptions {
    pub changed_paths: Option<Vec<PathBuf>>,
    /// Derive the change set from the manifest instead of `changed_paths`
    /// (`update`, Graphify 0.9.102, #4740). It applies only when
    /// `changed_paths` is `None` and `force` is false; a missing, unreadable
    /// or empty manifest, or one [`crate::watch_gate::base_matches`] cannot
    /// vouch for, keeps the full rebuild.
    pub incremental: bool,
    pub follow_symlinks: bool,
    pub force: bool,
    pub no_cluster: bool,
    pub acquire_lock: bool,
    pub block_on_lock: bool,
    pub out: Option<PathBuf>,
}
impl Default for RebuildOptions {
    fn default() -> Self {
        Self {
            changed_paths: None,
            incremental: false,
            follow_symlinks: false,
            force: false,
            no_cluster: false,
            acquire_lock: true,
            block_on_lock: false,
            out: None,
        }
    }
}
#[derive(Default, Serialize)]
pub struct RebuildResult {
    pub success: bool,
    pub changed: bool,
    pub messages: Vec<String>,
    pub nodes: usize,
    pub edges: usize,
    /// The rebuild already wrote the new graph's query snapshot.
    #[serde(skip)]
    pub prewarmed: bool,
}
pub fn rebuild(path: &Path, options: &RebuildOptions) -> Result<RebuildResult> {
    let result = rebuild_unwarmed(path, options)?;
    if result.success && result.changed && !result.prewarmed {
        let out = options
            .out
            .clone()
            .unwrap_or_else(|| path.join(paths::OUT_DIR.as_str()));
        crate::cli::prewarm_query_snapshot(&out.join("graph.json"));
    }
    Ok(result)
}
fn rebuild_unwarmed(path: &Path, options: &RebuildOptions) -> Result<RebuildResult> {
    let out = options
        .out
        .clone()
        .unwrap_or_else(|| path.join(paths::OUT_DIR.as_str()));
    // A watched folder that has become a link to another machine (a pull
    // replaced a folder above it), or an output folder that is or holds
    // one, is not rebuilt, before anything is queued or locked there
    // (GHSA-g6c9-j4vm-mwq4).
    crate::stored_paths::choose_folder(path);
    refuse_folder_leading_away(path)?;
    refuse_output_leading_away(&out)?;
    let mut opts = options.clone();
    if options.acquire_lock {
        // #1059: a request must not be dropped when another rebuild is
        // running. Queue before trying the lock so a lost race still records
        // the work: incremental requests append their paths to
        // `.pending_changes`, full requests leave `.pending_full` (#4274).
        //
        // Three request kinds, three records: explicit paths go to
        // `.pending_changes`, a full request leaves `.pending_full`, and a
        // derived incremental request (`update`) leaves `.pending_incremental`
        // (Graphify 0.9.102): it names no paths, and a full marker would
        // upgrade the holder that drains it.
        let mut queued = false;
        if !options.block_on_lock {
            match &options.changed_paths {
                None if options.incremental => {
                    queue_pending_incremental(&out)?;
                    queued = true;
                }
                None => {
                    queue_pending_full(&out)?;
                    queued = true;
                }
                Some(changed) if !changed.is_empty() => {
                    queue_pending(&out, changed)?;
                    queued = true;
                }
                Some(_) => {}
            }
        }
        let Some(_lock) = RebuildLock::acquire(&out, options.block_on_lock)? else {
            return Ok(RebuildResult {
                messages: vec![format!(
                    "Rebuild already in progress; {}.",
                    if queued {
                        "changes queued"
                    } else {
                        "nothing to queue"
                    }
                )],
                ..Default::default()
            });
        };
        // Drain what earlier contenders queued (and what was just queued
        // here). A queued full request upgrades this run to a full rebuild,
        // which supersedes the incremental work queued before it starts.
        //
        // An incremental request is not a full one although it also has no
        // paths: it derives its change set from the whole scan against the
        // manifest, so a drained path hint adds nothing and is not passed
        // (it would replace the derivation). A queued incremental request is
        // honoured even when this caller asked for none (Graphify 0.9.102).
        let queued_full = drain_pending_full(&out);
        let queued_incremental = drain_pending_incremental(&out);
        let pending = drain_pending(&out);
        let incremental = options.incremental || queued_incremental;
        let full = queued_full || (options.changed_paths.is_none() && !incremental);
        // Its derived change set already contains this caller's own paths, and
        // passing them would suppress the derivation the queued request is
        // waiting for (Graphify 0.9.134, #6153).
        opts.changed_paths = if full || queued_incremental {
            None
        } else {
            options
                .changed_paths
                .as_ref()
                .map(|a| merge_changed(&[a.clone(), pending]))
        };
        opts.incremental = incremental && !queued_full;
        opts.acquire_lock = false;
        let mut result = rebuild_inner(path, &out, &opts)?;
        // Late arrivals: even a full rebuild only saw files as they were when
        // it walked the corpus. Bounded so a storm of commits quiesces.
        for _ in 0..20 {
            // A pull during the rebuild may have turned the folder or the
            // output folder into a link to another machine.
            refuse_folder_leading_away(path)?;
            refuse_output_leading_away(&out)?;
            let late_full = drain_pending_full(&out);
            let late_incremental = drain_pending_incremental(&out);
            let late = drain_pending(&out);
            if !late_full && late.is_empty() && !late_incremental {
                break;
            }
            opts.changed_paths = (!late_full && !late_incremental).then_some(late);
            opts.incremental = (options.incremental || late_incremental) && !late_full;
            let r = rebuild_inner(path, &out, &opts)?;
            result.success &= r.success;
            result.changed |= r.changed;
            result.nodes = r.nodes;
            result.edges = r.edges;
            result.messages.extend(r.messages);
        }
        return Ok(result);
    }
    rebuild_inner(path, &out, &opts)
}
/// `.graphicle_labels.json` as a rebuild writes it: upstream's
/// `json.dumps({str(k): v for k, v in sorted(labels.items())},
/// ensure_ascii=False, indent=2) + "\n"`, so entries are ordered by community
/// id (reused labels and hub-filled ones interleave) and the file ends in a
/// newline.
/// The sidecar beside `.graphicle_labels.json` that holds hub-fallback
/// community names (#3334).
pub const PENDING_LABELS_FILE: &str = ".graphicle_labels.pending.json";
/// `int(k)` for a labels-file key, the way Python reads one.
fn label_cid(key: &str) -> Option<i64> {
    crate::llm_config::parse_integer(key)
}
/// The labels a rebuild uses (curated, pending and hub names merged) and the
/// community ids whose name belongs in the pending sidecar (upstream
/// `_rebuild_code`, 0.9.91): tracked names first, then pending ones for
/// communities without a tracked name; a name whose community changed is
/// dropped unless the shared members are a strict majority of both the saved
/// and the current set (#2298); every community left without a name gets its
/// hub, which is pending.
fn rebuild_labels(
    graph: &crate::graph::Graph,
    communities: &cluster::Communities,
    previous: &BTreeMap<String, i64>,
    cur_sigs: &Value,
    label_file: &Path,
    sig_file: &Path,
    pending_file: &Path,
) -> (Value, BTreeSet<i64>) {
    let in_communities = |cid: i64| communities.iter().any(|(c, _)| *c == cid);
    let placeholder = |cid: i64, v: &Value| v.as_str() == Some(format!("Community {cid}").as_str());
    let read = |path: &Path| {
        read_no_follow_bounded(path, 16 << 20)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    };
    // Tracked names; a key that is not an integer discards the whole file,
    // as upstream's comprehension does.
    let raw = read(label_file).unwrap_or(json!({}));
    let mut labels: BTreeMap<i64, Value> = BTreeMap::new();
    let mut raw_len = 0;
    if let Some(map) = raw.as_object() {
        let parsed: Option<Vec<(i64, &Value)>> = map
            .iter()
            .map(|(k, v)| label_cid(k).map(|c| (c, v)))
            .collect();
        if let Some(parsed) = parsed {
            raw_len = map.len();
            for (cid, v) in parsed {
                if in_communities(cid) && v.is_string() && !placeholder(cid, v) {
                    labels.insert(cid, v.clone());
                }
            }
        }
    }
    // Pending names, for communities without a tracked one. A bad key stops
    // the scan, keeping the names read before it.
    let mut pending_cids = BTreeSet::new();
    if let Some(map) = read(pending_file).as_ref().and_then(Value::as_object) {
        for (k, v) in map {
            let Some(cid) = label_cid(k) else {
                break;
            };
            if in_communities(cid)
                && !labels.contains_key(&cid)
                && v.is_string()
                && !placeholder(cid, v)
            {
                labels.insert(cid, v.clone());
                pending_cids.insert(cid);
            }
        }
    }
    // Saved membership signatures: string values only, and none at all when
    // a key is not an integer.
    let saved_sigs: BTreeMap<i64, String> = read(sig_file)
        .as_ref()
        .and_then(Value::as_object)
        .and_then(|map| {
            map.iter()
                .map(|(k, v)| Ok::<_, ()>((label_cid(k).ok_or(())?, v)))
                .collect::<std::result::Result<Vec<_>, ()>>()
                .ok()
        })
        .map(|pairs| {
            pairs
                .into_iter()
                .filter_map(|(c, v)| Some((c, v.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    let members = |cid: i64| -> &[Value] {
        communities
            .iter()
            .find(|(c, _)| *c == cid)
            .map(|(_, m)| m.as_slice())
            .unwrap_or(&[])
    };
    let stale: Vec<i64> = if !saved_sigs.is_empty() {
        labels
            .keys()
            .copied()
            .filter(|cid| {
                !cluster::label_still_applies(
                    *cid,
                    members(*cid),
                    previous,
                    saved_sigs.get(cid).map(String::as_str),
                    cur_sigs[cid.to_string()].as_str(),
                )
            })
            .collect()
    } else if raw_len != communities.len() {
        labels
            .keys()
            .copied()
            .filter(|cid| !cluster::label_still_applies(*cid, members(*cid), previous, None, None))
            .collect()
    } else {
        vec![]
    };
    for cid in &stale {
        labels.remove(cid);
        pending_cids.remove(cid);
    }
    let missing: cluster::Communities = communities
        .iter()
        .filter(|(c, _)| !labels.contains_key(c))
        .cloned()
        .collect();
    if let Some(hubs) = cluster::label_communities_by_hub(graph, &missing).as_object() {
        for (k, v) in hubs {
            if let Some(cid) = label_cid(k) {
                labels.insert(cid, v.clone());
                pending_cids.insert(cid);
            }
        }
    }
    let labels = Value::Object(
        labels
            .into_iter()
            .map(|(cid, v)| (cid.to_string(), v))
            .collect(),
    );
    (labels, pending_cids)
}
/// `labels` split into the tracked (curated) names and the pending ones.
fn split_labels(labels: &Value, pending_cids: &BTreeSet<i64>) -> (Value, Value) {
    let (mut curated, mut pending) = (serde_json::Map::new(), serde_json::Map::new());
    for (k, v) in labels.as_object().into_iter().flatten() {
        if label_cid(k).is_some_and(|cid| pending_cids.contains(&cid)) {
            pending.insert(k.clone(), v.clone());
        } else {
            curated.insert(k.clone(), v.clone());
        }
    }
    (Value::Object(curated), Value::Object(pending))
}
fn labels_text(labels: &Value) -> Result<String> {
    let mut entries: Vec<(&String, &Value)> = labels
        .as_object()
        .map(|m| m.iter().collect())
        .unwrap_or_default();
    entries.sort_by_key(|(k, _)| k.parse::<i64>().ok());
    let sorted: serde_json::Map<String, Value> = entries
        .into_iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut text = Vec::new();
    crate::python_json::write(&mut text, &Value::Object(sorted), Some(2), false)
        .map_err(crate::Error::from)?;
    text.push(b'\n');
    String::from_utf8(text).map_err(|e| e.to_string().into())
}
fn read_graph(path: &Path) -> Result<Value> {
    security::check_own_graph_size_cap(path)?;
    parse_graph(path)
}
fn read_no_follow_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    let file = crate::fsutil::open_no_follow(path).map_err(crate::Error::from)?;
    let meta = file.metadata().map_err(crate::Error::from)?;
    if !meta.is_file() {
        return Err(crate::Error::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        )));
    }
    let mut bytes = Vec::new();
    let _ = bytes.try_reserve_exact(usize::try_from(meta.len().min(max_bytes)).unwrap_or(0));
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(crate::Error::from)?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!(
            "{} exceeds maximum allowed size ({max_bytes} bytes)",
            path.display()
        )
        .into());
    }
    Ok(bytes)
}

fn read_local_bounded_graph(path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    let file = crate::fsutil::open_local(path).map_err(crate::Error::from)?;
    let meta = file.metadata().map_err(crate::Error::from)?;
    if !meta.is_file() {
        return Err(crate::Error::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        )));
    }
    let mut bytes = Vec::new();
    let _ = bytes.try_reserve_exact(usize::try_from(meta.len().min(max_bytes)).unwrap_or(0));
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(crate::Error::from)?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!(
            "{} exceeds maximum allowed size ({max_bytes} bytes)",
            path.display()
        )
        .into());
    }
    Ok(bytes)
}

/// [`read_graph`] without the size cap: the rebuild's own candidate, which it
/// wrote moments before. Upstream reads its temporary graph without the cap
/// too (`json.loads(graph_tmp.read_text())`); the cap guards the existing
/// graph.json.
fn parse_graph(path: &Path) -> Result<Value> {
    let b = read_local_bounded_graph(path, u64::MAX)?;
    let mut v = serde_json::from_slice::<Value>(&b).map_err(|e| {
        format!(
            "Cannot read {}: {e}. Refusing to overwrite; repair the graph and retry.",
            path.display()
        )
    })?;
    crate::stored_paths::drop_remote_sources(
        &mut v,
        &crate::stored_paths::Home::of(path.parent().unwrap_or(Path::new(""))),
    );
    if !v.is_object() || !v["nodes"].is_array() {
        return Err(format!("Invalid graph at {}; refusing to overwrite", path.display()).into());
    }
    Ok(v)
}
/// One node of a graph a rebuild wrote, as the shrink check and the HTML
/// read it: its `id`, `community` and `community_name` (`Null` where the
/// record has none, as indexing it reads them).
struct NodeFacts {
    id: Value,
    community: Value,
    community_name: Value,
}
impl NodeFacts {
    fn of(node: &Value) -> Self {
        NodeFacts {
            id: node["id"].clone(),
            community: node["community"].clone(),
            community_name: node["community_name"].clone(),
        }
    }
    fn view(&self) -> [&Value; 3] {
        [&self.id, &self.community, &self.community_name]
    }
}
/// The graph.json a rebuild wrote ([`read_candidate`]), as the rest of the
/// rebuild reads it.
enum Candidate {
    /// Read one record at a time: its [`canonical_graph_digest`] without
    /// topology, its nodes' [`NodeFacts`] and its edge field. The document
    /// (about as large as the graph) is never built.
    Streamed {
        full: [u8; 32],
        nodes: Vec<NodeFacts>,
        edges_key: &'static str,
    },
    /// The whole document, as [`read_graph`] reads it.
    Whole(Value),
}
impl Candidate {
    fn full_digest(&self) -> [u8; 32] {
        match self {
            Candidate::Streamed { full, .. } => *full,
            Candidate::Whole(data) => canonical_graph_digest(data, false),
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn check_shrink(
        &self,
        force: bool,
        old: &ShrinkBase,
        deletions: bool,
        rebuilt: Option<&BTreeSet<String>>,
        failed: &BTreeSet<String>,
        deleted: &BTreeSet<String>,
        messages: &mut Vec<String>,
    ) -> bool {
        match self {
            Candidate::Whole(data) => check_shrink_with(
                force, old, data, deletions, rebuilt, failed, deleted, messages,
            ),
            // Streamed only when the stored graph has no saved semantic node
            // (`read_candidate`), so none can be lost.
            Candidate::Streamed { nodes, .. } => shrink_allowed(
                force,
                old,
                ShrinkCandidate {
                    nodes: nodes.len(),
                    lost: &|_| vec![],
                    ids: &|| nodes.iter().map(|n| n.id.to_string()).collect(),
                    stripped: &|| vec![],
                },
                deletions,
                rebuilt,
                failed,
                deleted,
                messages,
            ),
        }
    }
}
/// The candidate graph at `path` (the rebuild's own temporary graph, read
/// without the size cap as [`parse_graph`] does), streamed record by record
/// unless `whole` (the shrink check then reads whole nodes) or the document
/// is not one the stream reader takes ([`stream_candidate`]).
fn read_candidate(path: &Path, whole: bool) -> Result<Candidate> {
    if !whole {
        let bytes = read_no_follow_bounded(path, u64::MAX)?;
        if let Some(candidate) = stream_candidate(&bytes) {
            return Ok(candidate);
        }
    }
    parse_graph(path).map(Candidate::Whole)
}
/// [`Candidate::Streamed`] of a graph document's text; `None` where it is
/// not a JSON object, has a repeated top-level key, a `nodes`, `links`,
/// `edges` or `hyperedges` field that is not an array, or no `nodes`.
fn stream_candidate(bytes: &[u8]) -> Option<Candidate> {
    use serde::de::Deserializer as _;
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let document = (&mut deserializer)
        .deserialize_map(CandidateVisitor {
            workers: crate::par::workers(None),
        })
        .ok()?;
    deserializer.end().ok()?;
    let nodes = document.nodes?;
    let has = |key: &str| document.entries.iter().any(|(k, _)| k == key);
    let edges_key = if !has("links") && has("edges") {
        "edges"
    } else {
        "links"
    };
    // `canonical_graph_digest(document, false)`: `built_at_commit` left out,
    // `directed` always present as a boolean, `hyperedges` as a list.
    let directed = json!(
        document
            .entries
            .iter()
            .find(|(k, _)| k == "directed")
            .and_then(|(_, entry)| match entry {
                StreamEntry::Value(value) => value.as_bool(),
                StreamEntry::Records(_) => None,
            })
            .unwrap_or(false)
    );
    // The keys are distinct (a repeated one is declined above), so the map
    // holds every entry, in the sorted order the digest reads them.
    let mut entries = document
        .entries
        .into_iter()
        .filter(|(k, _)| k != "built_at_commit")
        .collect::<BTreeMap<_, _>>();
    entries.insert("directed".into(), StreamEntry::Value(directed));
    entries
        .entry("hyperedges".into())
        .or_insert_with(|| StreamEntry::Records(vec![]));
    let full = digest_entries(entries.iter_mut().map(|(k, entry)| {
        (
            k.as_str(),
            match entry {
                StreamEntry::Records(digests) => DigestEntry::Records(std::mem::take(digests)),
                StreamEntry::Value(value) => DigestEntry::Value(&*value),
            },
        )
    }));
    Some(Candidate::Streamed {
        full,
        nodes,
        edges_key,
    })
}
/// A top-level field of a streamed document: a sorted array's record
/// digests, or the value itself.
enum StreamEntry {
    Records(Vec<[u8; 32]>),
    Value(Value),
}
struct StreamedDocument {
    entries: Vec<(String, StreamEntry)>,
    nodes: Option<Vec<NodeFacts>>,
}
struct CandidateVisitor {
    workers: usize,
}
impl<'de> serde::de::Visitor<'de> for CandidateVisitor {
    type Value = StreamedDocument;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a graph object")
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<StreamedDocument, A::Error> {
        let mut document = StreamedDocument {
            entries: vec![],
            nodes: None,
        };
        while let Some(key) = map.next_key::<String>()? {
            if document.entries.iter().any(|(k, _)| *k == key) {
                return Err(serde::de::Error::custom("repeated key"));
            }
            let entry = if SORTED_ARRAYS.contains(&key.as_str()) {
                let mut facts = (key == "nodes").then(Vec::new);
                let digests = map.next_value_seed(RecordDigests {
                    workers: self.workers,
                    facts: facts.as_mut(),
                })?;
                if facts.is_some() {
                    document.nodes = facts;
                }
                StreamEntry::Records(digests)
            } else {
                StreamEntry::Value(map.next_value()?)
            };
            document.entries.push((key, entry));
        }
        Ok(document)
    }
}
/// The canonical digests of an array's records ([`record_digests`]), made a
/// batch at a time on the run's workers; with `facts`, each record's
/// [`NodeFacts`] too.
struct RecordDigests<'a> {
    workers: usize,
    facts: Option<&'a mut Vec<NodeFacts>>,
}
impl<'de> serde::de::DeserializeSeed<'de> for RecordDigests<'_> {
    type Value = Vec<[u8; 32]>;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}
impl<'de> serde::de::Visitor<'de> for RecordDigests<'_> {
    type Value = Vec<[u8; 32]>;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("an array of records")
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(
        mut self,
        mut seq: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        const BATCH: usize = 8192;
        let mut digests = Vec::new();
        let mut batch = Vec::with_capacity(BATCH);
        loop {
            let item = seq.next_element::<Value>()?;
            let done = item.is_none();
            if let Some(item) = item {
                if let Some(facts) = self.facts.as_mut() {
                    facts.push(NodeFacts::of(&item));
                }
                batch.push(item);
            }
            if batch.len() == BATCH || done {
                digests.extend(record_digests(&batch, self.workers, None));
                batch.clear();
            }
            if done {
                return Ok(digests);
            }
        }
    }
}
/// The graph stored at `path` as [`paths::load_node_link_graph_owned`]
/// loads its parsed document, streamed from the text where the streaming
/// loader takes it. With `aggregate_above`, a graph with more nodes than
/// that is loaded as its topology alone: the HTML then renders the
/// aggregated community view, which reads no node or edge attribute.
fn load_stored_graph(
    path: &Path,
    edges_key: &str,
    aggregate_above: Option<i64>,
) -> Result<crate::graph::Graph> {
    let bytes = read_local_bounded_graph(path, u64::MAX)?;
    let text = String::from_utf8(bytes)
        .map_err(|e| crate::Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))?;
    if let Some(limit) = aggregate_above
        && let Some(graph) = crate::graph::Graph::from_node_link_json_topology(&text, edges_key)
        && graph.nodes.len() as i64 > limit
    {
        return Ok(graph);
    }
    if let Some(graph) = crate::graph::Graph::from_node_link_json_with_arcs(&text, edges_key) {
        return Ok(graph);
    }
    let data = serde_json::from_str::<Value>(&text).map_err(crate::Error::from)?;
    drop(text);
    paths::load_node_link_graph_owned(data)
}
fn stamp_manifest(
    out: &Path,
    detected: &Value,
    root: &Path,
    failed: &BTreeSet<String>,
) -> Result<()> {
    let mut files = detected["files"].as_object().cloned().unwrap_or_default();
    let mut scan = files
        .values()
        .flat_map(|v| v.as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect::<Vec<_>>();
    let failed_abs = failed
        .iter()
        .map(|s| resolved(Path::new(s)))
        .collect::<BTreeSet<_>>();
    for list in files.values_mut() {
        if let Some(a) = list.as_array_mut() {
            a.retain(|f| {
                f.as_str().is_none_or(|s| {
                    !failed.contains(s) && !failed_abs.contains(&resolved(Path::new(s)))
                })
            });
        }
    }
    // Lock files steer JS/TS resolution but are no corpus files: their rows
    // tell the next update whether one changed (Graphify 0.9.133, #6200).
    let locks = items(detected, "resolution_inputs");
    if !locks.is_empty() {
        scan.extend(locks.iter().filter_map(Value::as_str).map(str::to_string));
        files.insert("resolution_inputs".into(), json!(locks));
    }
    detect::save_manifest(
        &files,
        &out.join("manifest.json"),
        "ast",
        &detect::ManifestOptions {
            root: Some(root.into()),
            scan_corpus: Some(scan),
            clear_ast: Some(failed.iter().cloned().collect()),
            ..Default::default()
        },
    )
}
fn rebuild_inner(path: &Path, out: &Path, o: &RebuildOptions) -> Result<RebuildResult> {
    // Links made since the last batch or rebuild are seen ([`present`]).
    crate::fsutil::forget_link_checks();
    let watch_root = resolved(path);
    let project_root = if path.is_absolute() {
        watch_root.clone()
    } else {
        resolved(Path::new("."))
    };
    let mut result = RebuildResult::default();
    let mut timer = PhaseTimer::new();
    let excludes = build_excludes(out);
    let gitignore = build_gitignore(out);
    if build_docs(out) {
        crate::extractors::rst::ENABLED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    if build_flag(out, "routes") {
        crate::extractors::routes::ENABLED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let mut detector = detect::Detector::default();
    let graph_path = out.join("graph.json");
    let detect_options = detect::DetectOptions {
        follow_symlinks: Some(o.follow_symlinks),
        extra_excludes: excludes.clone(),
        gitignore,
        ..Default::default()
    };
    // A full rebuild that finds nothing to change records what it read; the
    // next one stops early when all of it is the same (`watch_gate`). The
    // scan is then all it does: the stored graph is not read.
    let state = match o.changed_paths {
        Some(_) => Err("an incremental rebuild"),
        None => crate::watch_gate::State::current(
            path,
            &watch_root,
            &project_root,
            out,
            o,
            &excludes,
            gitignore,
        ),
    };
    // A clustered build whose report is missing goes on past every
    // unchanged gate to restore it (Graphify 0.9.118, #4740).
    let report_missing = !o.no_cluster && !out.join("GRAPH_REPORT.md").exists();
    // A tree that cannot be recorded says so first.
    let pending = match (&state, o.force) {
        (Err(changed), _) => Err(*changed),
        (_, _) if report_missing => Err("GRAPH_REPORT.md is missing"),
        (Ok(state), false) => crate::watch_gate::before_scan(out, &watch_root, state),
        (Ok(_), true) => Err("--force"),
    };
    // The baseline an incremental `update` checks, noted after any rebuild
    // that stamps the manifest, an incremental one included.
    let base_state = match &state {
        Ok(state) => Some(state.clone()),
        Err(_) => crate::watch_gate::State::current(
            path,
            &watch_root,
            &project_root,
            out,
            o,
            &excludes,
            gitignore,
        )
        .ok(),
    };
    let state = state.ok();
    let mut scanned = None;
    let changed = match pending {
        Ok(pending) => {
            let detected = detector.detect(path, &detect_options)?;
            match pending.after_scan(&detected) {
                Ok(unchanged) => {
                    timer.mark("detect");
                    return stop_early(out, unchanged, result, timer);
                }
                Err(changed) => {
                    scanned = Some(detected);
                    changed
                }
            }
        }
        Err(changed) => changed,
    };
    if timer.enabled {
        eprintln!("[graphicle timing] no early stop: {changed}");
    }
    // The stored graph is parsed, and the ignore rules reconcile consults are
    // loaded (which may run `git ls-files`), while the corpus is detected:
    // none reads the others. A detection error still takes precedence, and an
    // error loading the ignore rules still surfaces after extraction.
    let (detected, (graph_seen, existing), mut ignore_states) = std::thread::scope(|scope| {
        // graph.json's stats as it is read: the record vouches for this graph
        // only (`watch_gate::record`).
        let loading = scope.spawn(|| {
            let seen = crate::watch_gate::FileStat::of(&graph_path);
            let profiled = crate::profile::span("detect.read_stored_graph");
            let existing = if graph_path.exists() {
                read_graph(&graph_path)
            } else {
                Ok(json!({}))
            };
            drop(profiled);
            (seen, existing)
        });
        let ignoring = scope.spawn(|| {
            let mut warning = detect::EncodingWarnings::default();
            let always = detect::IgnoreState::new(&watch_root, &excludes, false, &mut warning)?;
            let all = detect::IgnoreState::new(&watch_root, &excludes, gitignore, &mut warning)?;
            Ok::<_, crate::Error>((always, all, warning))
        });
        let detected = match scanned {
            Some(detected) => Ok(detected),
            None => detector.detect(path, &detect_options),
        };
        fn join<T>(handle: std::thread::ScopedJoinHandle<'_, T>) -> T {
            handle
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        }
        let existing = join(loading);
        (detected, existing, join(ignoring))
    });
    let detected = detected?;
    // Most of the corpus has no extractor (Graphify 0.9.103, #2942).
    if let Some(warning) = detected["unclassified_warning"].as_str() {
        result
            .messages
            .push(format!("[graphicle watch] warning: {warning}"));
    }
    // `update` (Graphify 0.9.102, #4740): the manifest records the content
    // hash of every file the last rebuild extracted, so the change set is
    // read off it instead of re-extracting the whole corpus; files that left
    // the disk join it, files still on disk but out of the scan are left to
    // the corpus sweep. The early stop above was tried first: it needs no
    // manifest and vouches for the whole graph. Without a manifest, or when
    // the engine build, the settings, the configuration above the root or
    // the manifest's writer changed since the last rebuild, this stays the
    // full rebuild, and so does `--force`. A derived rebuild that finds
    // nothing to change records the early stop only when a record vouched
    // for the graph it started from (`watch_gate::record_vouches`). An empty
    // change set takes the full update, which can record it. Files whose
    // content failed last time and have not changed since are not counted
    // as changed (`watch_gate::base_failed`).
    let mut derived = None;
    // Files whose content failed last time, with their stats then: the
    // manifest stamps none of them, and one that has not changed fails again.
    let prior_failed = crate::watch_gate::base_failed(out);
    let absolute = |p: &str| {
        let p = Path::new(p);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            project_root.join(p)
        }
    };
    // Whether the graph read is one a record vouched for: an incremental
    // update of it that finds nothing to change may record the early stop.
    let mut vouched = true;
    // A manifest cannot restore unchanged nodes when the graph it describes
    // is missing (Graphify 0.9.104, #5016).
    if o.incremental && o.changed_paths.is_none() && !o.force && graph_path.is_file() {
        let baseline = base_state
            .as_ref()
            .ok_or("no update baseline")
            .and_then(|state| crate::watch_gate::base_matches(out, state));
        let profiled = crate::profile::span("detect.load_manifest");
        let manifest =
            crate::detect_manifest::load_manifest(&out.join("manifest.json"), Some(&watch_root));
        drop(profiled);
        match baseline {
            Ok(()) if crate::cache_paths::truth(&manifest) => {
                let _profiled = crate::profile::span("detect.incremental_split");
                let split = crate::detect_manifest::incremental_from_full(
                    detected.clone(),
                    &manifest,
                    "ast",
                    Some(&watch_root),
                )?;
                let mut changed: Vec<PathBuf> = split["new_files"]
                    .as_object()
                    .into_iter()
                    .flat_map(|buckets| buckets.values())
                    .flat_map(|bucket| bucket.as_array().into_iter().flatten())
                    .filter_map(Value::as_str)
                    .map(PathBuf::from)
                    .collect();
                changed.extend(
                    items(&split, "deleted_files")
                        .iter()
                        .filter_map(Value::as_str)
                        .map(PathBuf::from),
                );
                let may_differ = |p: &PathBuf| {
                    let p = absolute(&p.to_string_lossy());
                    let key = p.to_string_lossy().into_owned();
                    prior_failed.get(&key).is_none_or(|stat| {
                        crate::watch_gate::FileStat::of(&p).as_ref() != Some(stat)
                    })
                };
                changed.retain(may_differ);
                let scanned: usize = detected["files"]
                    .as_object()
                    .into_iter()
                    .flat_map(|buckets| buckets.values())
                    .map(|bucket| bucket.as_array().map_or(0, Vec::len))
                    .sum();
                let moved_inputs: Vec<PathBuf> = items(&split, "changed_resolution_inputs")
                    .iter()
                    .filter_map(Value::as_str)
                    .map(&absolute)
                    .filter(may_differ)
                    .collect();
                // The repositories around the changed inputs and their JS/TS
                // files, when no file outside them can resolve differently
                // (Graphify 0.9.133, #6200).
                let scoped = (!moved_inputs.is_empty())
                    .then(|| {
                        let code = items(&detected["files"], "code")
                            .iter()
                            .filter_map(Value::as_str)
                            .map(PathBuf::from)
                            .collect::<Vec<_>>();
                        let roots = scoped_js_resolution_roots(&moved_inputs, &watch_root, &code)?;
                        let targets = scoped_js_targets(&code, &roots)?;
                        Some((roots.len(), targets))
                    })
                    .flatten();
                if !moved_inputs.is_empty() && scoped.is_none() {
                    // An unchanged importer may resolve differently when its
                    // configuration changes: re-resolve the corpus (Graphify
                    // 0.9.104, #5017).
                    result.messages.push(
                        "JS/TS resolution inputs changed; rebuilding the full code graph.".into(),
                    );
                } else if changed.is_empty() && scoped.is_none() {
                    // Nothing differs from the manifest: the full update runs,
                    // finds nothing to change and records the early stop, so
                    // the next update stops before scanning extraction at all
                    // (Graphicle's early stop, kept beside #4740).
                    if timer.enabled {
                        eprintln!(
                            "[graphicle timing] full update: none of the {scanned} scanned files differ from the manifest"
                        );
                    }
                } else {
                    if let Some((roots, targets)) = scoped {
                        let mut seen = changed.iter().cloned().collect::<BTreeSet<_>>();
                        changed.extend(
                            moved_inputs
                                .into_iter()
                                .chain(targets)
                                .filter(|p| seen.insert(p.clone())),
                        );
                        result.messages.push(format!(
                            "Incremental: JS/TS resolution inputs changed in {roots} root(s); re-extracting {} of {scanned} scanned files.",
                            changed.len()
                        ));
                    } else {
                        result.messages.push(format!(
                            "Incremental: re-extracting {} of {scanned} scanned files that changed since the last build.",
                            changed.len()
                        ));
                    }
                    derived = Some(changed);
                    vouched = crate::watch_gate::record_vouches(out, &graph_seen);
                    if !vouched {
                        // Nothing can be recorded: a stale record must not
                        // outlive this update either.
                        crate::watch_gate::forget(out);
                    }
                }
            }
            Ok(()) => {}
            Err(why) => {
                if timer.enabled {
                    eprintln!("[graphicle timing] full update: {why}");
                }
            }
        }
    }
    // The scanned files' stats before anything is extracted: a file that
    // changes while this rebuild runs keeps it from being recorded.
    let snapshot = state
        .as_ref()
        .map(|_| crate::watch_gate::Snapshot::begin(&detected));
    // The equality skips below compare parsed data, not layout: a multi-line
    // graph.json is still rewritten in the compact layout (0.9.86, #3413).
    let legacy_layout = graph_path.exists() && !paths::is_single_line(&graph_path).unwrap_or(false);
    let mut code = items(&detected["files"], "code")
        .iter()
        .filter_map(Value::as_str)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    // A document that detect() reclassified as a paper (Markdown notes quoting
    // an arXiv abstract) gets the same quick-scan when it has an AST
    // extractor; PDFs and plain .txt have none, so the filter keeps them out
    // (Graphify 0.9.96, #4750).
    // A `--code-only` graph opted out of documents, so its rebuilds skip
    // the quick-scan; document nodes already in it are kept untouched
    // (Graphify 0.9.101, #4923).
    let code_only = build_flag(out, "code_only");
    let (document_files, paper_files) = if code_only {
        (vec![], vec![])
    } else {
        (
            items(&detected["files"], "document"),
            items(&detected["files"], "paper"),
        )
    };
    let docs = document_files
        .iter()
        .chain(paper_files.iter())
        .filter_map(Value::as_str)
        .map(PathBuf::from)
        .filter(|p| extract::get_extractor(p).is_some())
        .collect::<Vec<_>>();
    code.extend(docs.clone());
    timer.mark("detect");
    let existing = existing?;
    timer.mark("load_existing");
    if code.is_empty() && !graph_path.exists() {
        result
            .messages
            .push("No code files found - nothing to rebuild.".into());
        return Ok(result);
    }
    let sp = StoredSourcePaths::new(&existing, out, &project_root, &watch_root).with_scan(&code);
    let semantic = items_ref(&existing, "nodes")
        .iter()
        .filter(|n| {
            !build::is_ast_tier(n)
                && ["document", "concept", "rationale", "paper", "code"]
                    .contains(&text(n, "file_type").as_str())
        })
        .map(|n| sp.identity(&text(n, "source_file")))
        .collect::<BTreeSet<_>>();
    let semantic_docs = docs
        .iter()
        .filter(|p| semantic.contains(&sp.absolute_identity(&p.to_string_lossy(), &project_root)))
        .map(|p| crate::detect_ignore::absolute_lexical(p))
        .collect::<BTreeSet<_>>();
    // `--routes`: a changed file that mounts routers, or one that shaped a
    // stored route's path from another file, can move routes declared in
    // unchanged files; such a change set rebuilds every file, as `update`
    // does (see `extractors::routes`).
    let changed_paths = o
        .changed_paths
        .as_ref()
        .or(derived.as_ref())
        .filter(|changed| {
            if !crate::extractors::routes::enabled() || !graph_path.exists() {
                return true;
            }
            let cwd = resolved(Path::new("."));
            let files = changed
                .iter()
                .flat_map(|raw| changed_candidates(raw, &cwd, &watch_root))
                .collect::<Vec<_>>();
            let moved = crate::extractors::routes::stored_mounts(&existing, |s| {
                PathBuf::from(sp.identity(s))
            })
            .moved_by(&files);
            if moved {
                result
                    .messages
                    .push("Route mounts changed - rebuilding every file.".into());
            }
            !moved
        });
    let full = changed_paths.is_none();
    let mut deleted = BTreeSet::new();
    let mut deleted_ids = BTreeSet::new();
    let mut targets = if let Some(changed) = changed_paths {
        let code_set = code
            .iter()
            .map(|p| crate::detect_ignore::absolute_lexical(p))
            .collect::<BTreeSet<_>>();
        let mut wanted = vec![];
        // An ignore-file change can bring in sources the prior graph never
        // had (Graphify 0.9.115, #5329).
        let mut ignore_rules_changed = false;
        for raw in changed {
            let cs = changed_candidates(raw, &resolved(Path::new(".")), &watch_root);
            if cs.iter().any(|p| {
                p.starts_with(&watch_root)
                    && p.file_name()
                        .is_some_and(|n| n == ".graphicleignore" || n == ".gitignore")
            }) {
                ignore_rules_changed = true;
            }
            if let Some(p) = cs.iter().find(|p| present(p) && code_set.contains(*p)) {
                if !wanted.contains(p) && !semantic_docs.contains(p) {
                    wanted.push(p.clone());
                }
                continue;
            }
            if cs.iter().any(|p| present(p) && p.starts_with(&watch_root)) {
                continue;
            }
            if let Some(p) = cs.iter().find(|p| p.starts_with(&watch_root)) {
                deleted_ids.insert(
                    crate::detect_ignore::absolute_lexical(p)
                        .to_string_lossy()
                        .into_owned(),
                );
                for root in [&project_root, &watch_root] {
                    deleted.insert(norm(&p.to_string_lossy(), Some(root)));
                }
            }
        }
        let mut wanted =
            crate::extractors::terraform::refresh_terraform_paths(&wanted, &code, changed);
        // Cached extraction still avoids reparsing unchanged files.
        if ignore_rules_changed {
            wanted = code
                .iter()
                .map(|p| crate::detect_ignore::absolute_lexical(p))
                .filter(|p| !semantic_docs.contains(p))
                .collect();
        }
        // With an existing graph an empty batch can still have stale sources
        // (a rename to an unsupported suffix), so only a first build skips.
        if wanted.is_empty() && deleted.is_empty() && !graph_path.exists() {
            result.success = true;
            result
                .messages
                .push("No tracked code files in change set - skipping rebuild.".into());
            return Ok(result);
        }
        wanted
    } else {
        code.iter()
            .filter(|p| !semantic_docs.contains(&crate::detect_ignore::absolute_lexical(p)))
            .cloned()
            .collect()
    };
    let mut context_nodes = vec![];
    let mut context_edges = vec![];
    let mut context_stub_ids = BTreeSet::new();
    // Unchanged files re-extracted only because a neighbour changed: their
    // AST cache entry would replay how their imports resolved before the
    // change, so they are parsed again (Graphify 0.9.126, #5722).
    let mut neighbour_partners: Vec<PathBuf> = vec![];
    if !full && graph_path.exists() {
        // A C++ fold is proved again from all its live files (Graphify
        // 0.9.106, dd8a3148).
        targets = crate::cpp_reconcile::cpp_reconciliation_paths(
            &targets,
            items_ref(&existing, "nodes"),
            &project_root,
            Some(&code[..]),
            &deleted_ids.iter().map(PathBuf::from).collect::<Vec<_>>(),
        );
        neighbour_partners = incremental_partners(
            &targets,
            &deleted_ids.iter().map(|d| d.replace('\\', "/")).collect(),
            &code,
            items_ref(&existing, "nodes"),
            if existing.get("links").is_some() {
                items_ref(&existing, "links")
            } else {
                items_ref(&existing, "edges")
            },
            &|sf: &str| (!sf.is_empty()).then(|| sp.absolute_identity(sf, &project_root)),
            &watch_root,
            &|p: &Path| semantic_docs.contains(p),
        );
        targets.extend(neighbour_partners.iter().cloned());
        let live = code
            .iter()
            .map(|p| sp.absolute_identity(&p.to_string_lossy(), &project_root))
            .filter(|s| {
                !deleted_ids.contains(s)
                    && !targets
                        .iter()
                        .any(|p| sp.absolute_identity(&p.to_string_lossy(), &project_root) == *s)
            })
            .collect::<BTreeSet<_>>();
        // Sourceless stub ids an unchanged file holds salted with its path:
        // a re-extracted file referencing the same type salts its copy as
        // well (Graphify 0.9.127, #5800).
        context_stub_ids = context_salted_stub_ids(
            items_ref(&existing, "nodes"),
            if existing.get("links").is_some() {
                items_ref(&existing, "links")
            } else {
                items_ref(&existing, "edges")
            },
            &|sf: &str| (!sf.is_empty()).then(|| sp.absolute_identity(sf, &project_root)),
            &watch_root,
            &live,
        );
        for n in items_ref(&existing, "nodes") {
            if text(n, "id").is_empty()
                || !build::is_ast_tier(n)
                // Anchored as `live` is (Graphify 0.9.102, #4740): a copied
                // checkout's root marker named the old location, every stored
                // node read as absent and the changed batch lost its
                // cross-file edges.
                || !live.contains(&sp.absolute_identity(&text(n, "source_file"), &project_root))
            {
                continue;
            }
            let mut c = json!({});
            for k in ["id", "label", "source_file", "file_type", "type"] {
                c[k] = n[k].clone();
            }
            // `--routes`: requests in re-extracted files reach stored routes.
            if text(n, "node_kind") == "route" {
                for k in ["node_kind", "route_method", "route_path"] {
                    c[k] = n[k].clone();
                }
            }
            for k in CONTEXT_MARKERS {
                // C++ lookup facts are kept even when empty: an empty field
                // table still proves a class body (Graphify 0.9.105).
                let value = &n[k];
                if build::truthy(value)
                    || (k.starts_with("_cpp_") && (value.is_object() || value.is_array()))
                {
                    c[k] = n[k].clone();
                }
            }
            let mut meta = json!({});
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
                if let Some(v) = n["metadata"].get(k) {
                    meta[k] = v.clone();
                }
            }
            if !meta.as_object().unwrap().is_empty() {
                c["metadata"] = meta;
            }
            context_nodes.push(c);
        }
        for e in items_ref(
            &existing,
            if existing.get("links").is_some() {
                "links"
            } else {
                "edges"
            },
        ) {
            // A `references` edge with context `return_type` comes too
            // (Graphify 0.9.96, #4726): it types a method result for member
            // calls in re-extracted files.
            // Go `type_constraint` references complete an unchanged
            // interface's method set, which interface dispatch matches
            // against (Graphify 0.9.128, c4aa7646).
            let return_type = text(e, "relation") == "references"
                && matches!(
                    text(e, "context").as_str(),
                    "return_type" | "type_constraint"
                );
            let relation = text(e, "relation");
            let Some(relation) = context_relation(&relation, &text(e, "source_file"))
                .or(return_type.then_some("references"))
            else {
                continue;
            };
            if !build::is_ast_tier(e)
                || !live.contains(&sp.absolute_identity(&text(e, "source_file"), &project_root))
            {
                continue;
            }
            let mut c = json!({});
            for k in ["source", "target", "relation", "source_file"] {
                c[k] = e[k].clone();
            }
            c["relation"] = json!(relation);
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
                    c["metadata"]["ruby_lexical_scopes"] =
                        e["metadata"]["ruby_lexical_scopes"].clone();
                }
            }
            context_edges.push(c);
        }
    }
    timer.mark("context");
    // Everything the rest of the rebuild reads from the stored graph is taken
    // now, before extraction: the comparison digests, communities and shrink
    // base once the new graph is built, and what reconcile keeps of it (its
    // eviction decisions and the records that may survive; see
    // `watch_reconcile::plan`). The stored document, about as large as the
    // new graph, is then released before the new graph is extracted.
    // `--no-cluster` compares the whole stored document below and keeps it.
    let (mut stored, plan) = std::thread::scope(|scope| {
        let stored = scope.spawn(|| StoredGraph::of(&existing));
        let plan = ignore_states.as_mut().ok().map(|(always, all, warning)| {
            crate::watch_reconcile::plan(
                &existing,
                &crate::watch_reconcile::ReconcileOptions {
                    out,
                    project_root: &project_root,
                    watch_root: &watch_root,
                    code_files: &code,
                    extract_targets: &targets,
                    full,
                    deleted_paths: &mut deleted,
                    deleted_identities: &deleted_ids,
                },
                |p, full| {
                    if full {
                        all.predicate(p, warning).unwrap_or(false)
                    } else {
                        always.predicate(p, warning).unwrap_or(false)
                    }
                },
            )
        });
        let stored = stored
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        (stored, plan)
    });
    // Freed here and handed back to the system at once (`par::trim`): on a
    // small repository the whole rebuild is shorter than the allocator's
    // purge delay, and the extraction would otherwise grow on top of it.
    let existing = if o.no_cluster {
        existing
    } else {
        drop(existing);
        crate::par::trim();
        Value::Null
    };
    timer.mark("plan");
    let extraction = if targets.is_empty() {
        Ok(json!({"nodes":[],"edges":[],"hyperedges":[],"input_tokens":0,"output_tokens":0}))
    } else {
        extract::extract(
            &targets,
            &extract::ExtractOptions {
                cache_root: Some(watch_root.clone()),
                resolution_context_nodes: context_nodes,
                resolution_context_edges: context_edges,
                resolution_context_stub_ids: context_stub_ids.into_iter().collect(),
                refresh_paths: neighbour_partners,
                ..Default::default()
            },
        )
    };
    let mut extraction = extraction?;
    timer.mark("extract");
    rebase(&mut extraction, &watch_root, &project_root);
    let failed = items_ref(&extraction, "failed_sources")
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect::<BTreeSet<_>>();
    // A failure that the file's content does not decide may pass on a retry,
    // which a record would skip (`watch_gate::record`).
    let content_failed = items_ref(&extraction, "content_failed_sources")
        .iter()
        .filter_map(Value::as_str)
        .collect::<BTreeSet<_>>();
    let retryable = failed.iter().any(|f| !content_failed.contains(f.as_str()));
    // The baseline's content-failed files: this extraction's, and for an
    // incremental update the earlier ones it did not re-extract.
    let mut failed_now: BTreeMap<String, crate::watch_gate::FileStat> = BTreeMap::new();
    if let Some(changed) = &derived {
        let redone: BTreeSet<String> = changed
            .iter()
            .map(|p| {
                absolute(&p.to_string_lossy())
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        failed_now.extend(
            prior_failed
                .iter()
                .filter(|(path, _)| !redone.contains(*path))
                .map(|(path, stat)| (path.clone(), stat.clone())),
        );
    }
    for path in content_failed.iter().copied() {
        let path = absolute(path);
        if let Some(stat) = crate::watch_gate::FileStat::of(&path) {
            failed_now.insert(path.to_string_lossy().into_owned(), stat);
        }
    }
    // An error loading the ignore rules surfaces here, after extraction.
    ignore_states?;
    if graph_path.exists()
        && let Some(plan) = plan
    {
        extraction = crate::watch_reconcile::finish(
            plan,
            extraction,
            &mut crate::watch_reconcile::ReconcileOptions {
                out,
                project_root: &project_root,
                watch_root: &watch_root,
                code_files: &code,
                extract_targets: &targets,
                full,
                deleted_paths: &mut deleted,
                deleted_identities: &deleted_ids,
            },
            &mut result.messages,
        )?;
    }
    timer.mark("reconcile");
    relativize(&mut extraction, &project_root, Some(&watch_root));
    let mut rebuilt = if full {
        code.iter()
            .filter_map(|p| p.strip_prefix(&project_root).ok())
            .map(|p| norm(&p.to_string_lossy(), Some(&project_root)))
            .collect::<BTreeSet<_>>()
    } else {
        targets
            .iter()
            .map(|p| norm(&p.to_string_lossy(), Some(&project_root)))
            .collect()
    };
    rebuilt.extend(deleted.iter().cloned());
    let normalized_failed = failed
        .iter()
        .map(|s| norm(s, Some(&project_root)))
        .collect::<BTreeSet<_>>();
    fs::create_dir_all(out).map_err(crate::Error::from)?;
    if o.no_cluster {
        // Normalised to "links" like the clustered path; parallel edges are
        // deduplicated (#1317). Run-only extraction keys are left out, and
        // hyperedges are always written so a first build and a reconciled
        // rebuild of one tree give the same file (0.9.80).
        let mut nodes = build::dedupe_nodes(items_ref(&extraction, "nodes"))?;
        build::disambiguate_file_labels_in_nodes(&mut nodes);
        let links = build::dedupe_edges(items_ref(&extraction, "edges"))?;
        // C# methods display with their owning type, as in the build
        // (Graphify 0.9.98, #4883).
        build::qualify_csharp_method_labels_in_nodes(&mut nodes, &links);
        let mut candidate = serde_json::Map::new();
        for (k, v) in extraction.as_object().into_iter().flatten() {
            if !matches!(k.as_str(), "edges" | "nodes")
                && !extract::RUN_ONLY_EXTRACTION_KEYS.contains(&k.as_str())
            {
                candidate.insert(k.clone(), v.clone());
            }
        }
        candidate.insert("nodes".into(), Value::Array(nodes));
        candidate.insert("links".into(), Value::Array(links));
        candidate.insert(
            "hyperedges".into(),
            Value::Array(items(&extraction, "hyperedges")),
        );
        // Inherit the stored graph's directed flag (#2342).
        candidate.insert(
            "directed".into(),
            json!(build::truthy(&existing["directed"])),
        );
        let mut candidate = Value::Object(candidate);
        // The raw merged extraction gets build_from_json's endpoint rules:
        // import stubs, normalization twins, no dangling edge (#4189).
        let dropped = build::finalize_raw_graph_endpoints(&mut candidate);
        if dropped > 0 {
            result
                .messages
                .push(build::schema_invalid_edges_warning(dropped));
        }
        if legacy_layout
            || canonical_graph_key(&existing, false) != canonical_graph_key(&candidate, false)
        {
            let mut refusal = vec![];
            if !check_shrink(
                o.force,
                &existing,
                &candidate,
                !deleted.is_empty(),
                Some(&rebuilt),
                &normalized_failed,
                &deleted,
                &mut refusal,
            ) {
                return Err(refused(&refusal));
            }
            export::backup_if_protected(out, &mut build::Diagnostics::default());
            // Renamed over graph.json itself, as upstream's `_rebuild_code`
            // replaces it (`os_replace_with_fallback(graph_tmp,
            // existing_graph)`): a symlink there is replaced, never written
            // through. The clustered path below does the same.
            paths::replace_file(
                &graph_path,
                ".graph.",
                paths::compact_json_text(&candidate)
                    .map_err(crate::Error::from)?
                    .as_bytes(),
                paths::NewMode::Default,
            )
            .map_err(crate::Error::from)?;
            result.changed = true;
        }
        crate::fsutil::write_no_follow(
            &out.join(".graphicle_root"),
            root_marker_value(path)?.as_bytes(),
        )
        .map_err(crate::Error::from)?;
        stamp_manifest(out, &detected, &watch_root, &failed)?;
        crate::watch_gate::note_base(out, base_state.as_ref(), &failed_now);
        let manifest_seen = crate::watch_gate::FileStat::of(&out.join("manifest.json"));
        result.success = true;
        result.nodes = items_ref(&candidate, "nodes").len();
        result.edges = items_ref(&candidate, "links").len();
        if result.changed {
            crate::watch_gate::forget(out);
        } else if let (Some(state), Some(snapshot)) = (&state, &snapshot) {
            let seen = crate::watch_gate::Seen {
                snapshot,
                graph: graph_seen,
                manifest: manifest_seen,
                retryable,
                vouched,
            };
            let made =
                crate::watch_gate::record(out, state, &detected, &seen, result.nodes, result.edges);
            not_recorded(made, &timer);
        }
        return Ok(result);
    }
    // The extraction's records move into the graph (nothing reads them
    // after the build), so the build holds one copy of them, not two.
    let graph = build::build_from_json_consuming(
        &mut extraction,
        stored.directed,
        None,
        &mut build::Diagnostics::default(),
    )?;
    // Nothing reads the extraction after the build; its records are handed
    // back before clustering allocates, as `extract` does.
    drop(extraction);
    crate::par::trim();
    timer.mark("build");
    // The digest is made from the graph's records one at a time, not from its
    // node-link document (`graph_topology_digest`).
    let topology_unchanged = graph_path.exists()
        && !legacy_layout
        && !report_missing
        && stored.topology == graph_topology_digest(&graph);
    timer.mark("topology_compare");
    if topology_unchanged {
        stamp_manifest(out, &detected, &watch_root, &failed)?;
        crate::watch_gate::note_base(out, base_state.as_ref(), &failed_now);
        let manifest_seen = crate::watch_gate::FileStat::of(&out.join("manifest.json"));
        reconcile_stored_html(out, &graph_path, &mut result.messages);
        result.success = true;
        result.nodes = graph.nodes.len();
        result.edges = graph.edge_count();
        if let (Some(state), Some(snapshot)) = (&state, &snapshot) {
            let seen = crate::watch_gate::Seen {
                snapshot,
                graph: graph_seen,
                manifest: manifest_seen,
                retryable,
                vouched,
            };
            let made =
                crate::watch_gate::record(out, state, &detected, &seen, result.nodes, result.edges);
            not_recorded(made, &timer);
        }
        result
            .messages
            .push("No code-graph topology changes detected; outputs left untouched.".into());
        timer.mark("manifest_html");
        timer.report("rebuild(topology-unchanged)");
        return Ok(result);
    }
    let mut communities = cluster::cluster(&graph, 1.0, None, "auto")?;
    let previous = std::mem::take(&mut stored.communities);
    if !previous.is_empty() {
        let previous = previous.iter().map(|(k, v)| (json!(k), *v)).collect();
        communities = cluster::remap_communities_to_previous(&communities, &previous)?;
    }
    timer.mark("cluster");
    let cur_sigs = cluster::community_member_sigs(&communities);
    let label_file = out.join(".graphicle_labels.json");
    let sig_file = out.join(".graphicle_labels.json.sig");
    // Hub-fallback names live in their own sidecar (#3334), so the tracked
    // labels file only ever holds names someone set (manual or LLM).
    let pending_file = out.join(PENDING_LABELS_FILE);
    let (labels, pending_cids) = rebuild_labels(
        &graph,
        &communities,
        &previous,
        &cur_sigs,
        &label_file,
        &sig_file,
        &pending_file,
    );
    timer.mark("labels");
    let commit = export::git_head(Some(&watch_root));
    timer.mark("git_head");
    // The report's analyses only read the graph: they run side by side, and
    // their errors are raised in the order the sequential version met them.
    let (cohesion, gods, surprises, questions) = std::thread::scope(|scope| {
        let cohesion = scope.spawn(|| cluster::score_all(&graph, &communities));
        let gods = scope.spawn(|| crate::analyze::god_nodes(&graph, 10, None));
        let surprises = scope.spawn(|| {
            crate::analyze::surprising_connections(
                &graph,
                &communities,
                crate::analyze::SURPRISES_TOP_N,
            )
        });
        let questions = crate::analyze::suggest_questions(
            &graph,
            &communities,
            labels.as_object().unwrap(),
            crate::analyze::QUESTIONS_TOP_N,
        );
        fn join<T>(handle: std::thread::ScopedJoinHandle<'_, T>) -> T {
            handle
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        }
        (join(cohesion), join(gods), join(surprises), questions)
    });
    let (gods, surprises, questions) = (gods?, surprises?, questions?);
    let report = crate::report::generate(
        &graph,
        &json!({"communities":cluster::communities_to_json(&communities),"cohesion_scores":cohesion,"community_labels":labels,"god_node_list":gods,"surprise_list":surprises,"detection_result":{"total_files":code.len(),"total_words":detected["total_words"].as_u64().unwrap_or(0),"files":{"code":code},"unclassified":detected.get("unclassified").cloned().unwrap_or_else(|| json!([])),"unclassified_warning":detected.get("unclassified_warning").cloned().unwrap_or(Value::Null)},"token_cost":crate::report::load_report_token_cost(out),"root":report_root_label(path),"suggested_questions":questions,"built_at_commit":commit,"learning":crate::report::load_learning_for_report(&graph_path)}),
    )?;
    timer.mark("report");
    // A randomly named file in the output folder, created exclusively, then
    // renamed over graph.json below and removed if the rebuild stops first.
    // A deliberate difference: upstream writes the fixed name
    // `.graph.tmp.json`, through a link if a repository commits one there.
    let mut builder = tempfile::Builder::new();
    builder.prefix(".graph.").suffix(".tmp.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // A new file's mode (0666 less the umask): `to_json` keeps the mode
        // of the file it replaces, and graph.json is not private.
        builder.permissions(fs::Permissions::from_mode(0o666));
    }
    let mut tmp = builder
        .tempfile_in(out)
        .map_err(crate::Error::from)?
        .into_temp_path();
    export::to_json(
        &graph,
        &communities,
        &tmp,
        &export::JsonOptions {
            force: true,
            built_at_commit: commit,
            community_labels: labels
                .as_object()
                .unwrap()
                .iter()
                .filter_map(|(k, v)| Some((k.parse().ok()?, v.clone())))
                .collect(),
            original_links: None,
        },
        &mut build::Diagnostics::default(),
    )?;
    timer.mark("export_tmp");
    // The comparisons below read JSON only; the graph is not needed again.
    let (graph_nodes, graph_edges) = (graph.nodes.len(), graph.edge_count());
    drop(communities);
    drop(graph);
    crate::par::trim();
    // Read record by record (`read_candidate`) unless the shrink check reads
    // whole nodes.
    let candidate = read_candidate(&tmp, has_saved_semantic(&stored.shrink))?;
    // The reader's batches and buffers are handed back before the query
    // snapshot and the HTML load the new graph.
    crate::par::trim();
    let old_report = read_no_follow_bounded(&out.join("GRAPH_REPORT.md"), 32 << 20)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default();
    let same_graph = graph_path.exists()
        && !crate::fsutil::is_link(&graph_path)
        && !legacy_layout
        && stored.full == candidate.full_digest();
    // A matching graph is kept when the report matches too, or when the
    // report is missing and is restored beside it (Graphify 0.9.118).
    let report_missing = !out.join("GRAPH_REPORT.md").exists();
    let unchanged = same_graph
        && (report_missing || report_for_compare(&old_report) == report_for_compare(&report));
    timer.mark("final_compare");
    if unchanged {
        drop(tmp);
        if report_missing {
            paths::write_output_text(&out.join("GRAPH_REPORT.md"), &report)
                .map_err(crate::Error::from)?;
            result
                .messages
                .push(format!("GRAPH_REPORT.md restored in {}", out.display()));
            reconcile_stored_html(out, &graph_path, &mut result.messages);
        }
    } else {
        let mut refusal = vec![];
        if !candidate.check_shrink(
            o.force,
            &stored.shrink,
            !deleted.is_empty(),
            Some(&rebuilt),
            &normalized_failed,
            &deleted,
            &mut refusal,
        ) {
            drop(tmp);
            return Err(refused(&refusal));
        }
        crate::fsutil::write_no_follow(&out.join(crate::exporters::html::HTML_STALE_MARKER), b"")
            .map_err(crate::Error::from)?;
        export::backup_if_protected(out, &mut build::Diagnostics::default());
        paths::os_replace_with_fallback(&tmp, &graph_path).map_err(crate::Error::from)?;
        // Renamed into place: there is nothing left to remove.
        tmp.disable_cleanup(true);
        paths::write_output_text(&out.join("GRAPH_REPORT.md"), &report)
            .map_err(crate::Error::from)?;
        // Split back into the tracked (curated) file and the pending
        // (hub-fallback) sidecar (#3334); the report and graph.json above used
        // the merged labels.
        let (curated, pending) = split_labels(&labels, &pending_cids);
        paths::write_output_text(&label_file, &labels_text(&curated)?)
            .map_err(crate::Error::from)?;
        if pending.as_object().is_some_and(|m| !m.is_empty()) {
            paths::write_output_text(&pending_file, &labels_text(&pending)?)
                .map_err(crate::Error::from)?;
        } else {
            // Every community has a curated name, or none is pending this run:
            // an emptied sidecar would otherwise stay forever.
            match fs::remove_file(&pending_file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(crate::Error::from(e));
                }
                _ => {}
            }
        }
        paths::write_output_json(&sig_file, &cur_sigs, None, false).map_err(crate::Error::from)?;
    }
    timer.mark("write_outputs");
    // A full rebuild writes the new graph's query snapshot (see `rebuild`)
    // while the manifest is written, instead of after it. A changed-paths
    // rebuild leaves it to `rebuild`: it may run again for changes queued
    // meanwhile. The snapshot's graph is released before the HTML loads its
    // own: two graphs are never resident at once.
    let prewarm = !unchanged && full;
    // The candidate document is read for the last time by the HTML below.
    let mut candidate = Some(candidate);
    let mut manifest_seen = None;
    std::thread::scope(|scope| -> Result<()> {
        let warm = prewarm.then(|| scope.spawn(|| crate::cli::prewarm_query_snapshot(&graph_path)));
        crate::fsutil::write_no_follow(
            &out.join(".graphicle_root"),
            root_marker_value(path)?.as_bytes(),
        )
        .map_err(crate::Error::from)?;
        stamp_manifest(out, &detected, &watch_root, &failed)?;
        crate::watch_gate::note_base(out, base_state.as_ref(), &failed_now);
        manifest_seen = crate::watch_gate::FileStat::of(&out.join("manifest.json"));
        timer.mark("manifest");
        if let Some(warm) = warm {
            let _ = warm.join();
        }
        crate::par::trim();
        timer.mark("prewarm");
        if !unchanged && let Some(candidate) = candidate.take() {
            match candidate {
                Candidate::Whole(data) => reconcile_html_owned(out, data, &mut result.messages),
                Candidate::Streamed {
                    nodes, edges_key, ..
                } => reconcile_html_with(
                    out,
                    HtmlSource::Stored {
                        path: &graph_path,
                        nodes,
                        edges_key,
                    },
                    &mut result.messages,
                ),
            };
            for entry in fs::read_dir(out).map_err(crate::Error::from)?.flatten() {
                let p = entry.path();
                if p.file_name()
                    .is_some_and(|s| s.to_string_lossy().ends_with("-callflow.html"))
                    && let Err(e) = crate::callflow_html::dispatch(
                        &json!({"function":"write_callflow_html","args":[{"graph":graph_path,"report":out.join("GRAPH_REPORT.md"),"labels":label_file,"output":p,"verbose":false}]}),
                    )
                {
                    result
                        .messages
                        .push(format!("callflow HTML update skipped: {e}"));
                }
            }
        }
        timer.mark("html");
        Ok(())
    })?;
    result.prewarmed = prewarm;
    if !unchanged {
        crate::watch_gate::forget(out);
    } else if let (Some(state), Some(snapshot)) = (&state, &snapshot) {
        let seen = crate::watch_gate::Seen {
            snapshot,
            graph: graph_seen,
            manifest: manifest_seen,
            retryable,
            vouched,
        };
        let made =
            crate::watch_gate::record(out, state, &detected, &seen, graph_nodes, graph_edges);
        not_recorded(made, &timer);
    }
    timer.report(if full {
        "rebuild(full)"
    } else {
        "rebuild(incremental)"
    });
    result.success = true;
    result.changed = !unchanged;
    result.nodes = graph_nodes;
    result.edges = graph_edges;
    Ok(result)
}
/// GRAPHICLE_WATCH_TIMING=1: why a full rebuild that found nothing to change
/// left no record (`watch_gate::record`).
fn not_recorded(made: std::result::Result<(), crate::watch_gate::Changed>, timer: &PhaseTimer) {
    if let Err(why) = made
        && timer.enabled
    {
        eprintln!("[graphicle timing] not recorded: {why}");
    }
}
/// The early stop of a full rebuild whose inputs are the ones the last full
/// rebuild recorded when it found nothing to change (`watch_gate`): what
/// that rebuild would do besides leaving graph.json, the report and the
/// labels as they are, without extracting anything. Every file has the
/// stats it had then, so the manifest it would stamp is the one on disk;
/// graph.html is reconciled as the rebuild reconciles it, and the record
/// stays as it is.
fn stop_early(
    out: &Path,
    unchanged: crate::watch_gate::Unchanged,
    mut result: RebuildResult,
    mut timer: PhaseTimer,
) -> Result<RebuildResult> {
    reconcile_stored_html(out, &out.join("graph.json"), &mut result.messages);
    result.success = true;
    result.nodes = unchanged.nodes;
    result.edges = unchanged.edges;
    result
        .messages
        .push("No relevant changes; outputs left untouched.".into());
    timer.mark("no_change");
    timer.report("rebuild(no-change)");
    Ok(result)
}
pub fn check_update(path: &Path, messages: &mut Vec<String>) -> bool {
    let flag = path.join(paths::OUT_DIR.as_str()).join("needs_update");
    // Not looked at through a link to another machine (GHSA-g6c9-j4vm-mwq4).
    if crate::fsutil::may_follow(&flag) && flag.exists() {
        messages.push(format!(
            "[graphicle check-update] Pending non-code changes in {}.",
            path.display()
        ));
        messages.push(
            "[graphicle check-update] Run `/graphicle --update` to apply semantic re-extraction."
                .into(),
        );
    }
    true
}
pub fn notify_only(path: &Path) -> Result<PathBuf> {
    // Nothing is written in an output folder that leads to another machine
    // (GHSA-g6c9-j4vm-mwq4).
    refuse_output_leading_away(&path.join(paths::OUT_DIR.as_str()))?;
    let flag = path.join(paths::OUT_DIR.as_str()).join("needs_update");
    fs::create_dir_all(flag.parent().unwrap()).map_err(crate::Error::from)?;
    crate::fsutil::write_no_follow(&flag, b"1").map_err(crate::Error::from)?;
    Ok(flag)
}
/// The suffix a changed path is judged by: the project's declared language
/// for its extension, if any (0.9.87, #2961).
fn watched_suffix(p: &Path) -> String {
    crate::rcfile::effective_suffix(p).to_lowercase()
}
pub fn has_non_code(batch: &[PathBuf]) -> bool {
    batch
        .iter()
        .any(|p| !crate::detect_types::contains("CODE_EXTENSIONS", &watched_suffix(p)))
}
/// Whether a changed path is there, without following a symbolic link that
/// leads to another machine (GHSA-g6c9-j4vm-mwq4): such a file counts as
/// removed.
pub(crate) fn present(p: &Path) -> bool {
    // The link checks are remembered only within one batch or rebuild: each
    // caller forgets them first (`forget_link_checks`), so a folder that has
    // since become a link is seen.
    crate::fsutil::may_follow(p) && p.exists()
}
/// Whether `p` has a code file's extension.
pub(crate) fn is_code(p: &Path) -> bool {
    crate::detect_types::contains("CODE_EXTENSIONS", &watched_suffix(p))
}
pub fn batch_triggers_rebuild(batch: &[PathBuf]) -> bool {
    crate::fsutil::forget_link_checks();
    batch.iter().any(|p| !present(p) || is_code(p))
}
pub fn batch_needs_llm_flag(batch: &[PathBuf]) -> bool {
    crate::fsutil::forget_link_checks();
    has_non_code(
        &batch
            .iter()
            .filter(|p| present(p))
            .cloned()
            .collect::<Vec<_>>(),
    )
}
fn watched(p: &Path) -> bool {
    [
        "CODE_EXTENSIONS",
        "DOC_EXTENSIONS",
        "PAPER_EXTENSIONS",
        "IMAGE_EXTENSIONS",
    ]
    .iter()
    .any(|k| crate::detect_types::contains(k, &watched_suffix(p)))
}
type Stats = BTreeMap<PathBuf, (u64, u128)>;
/// The size and modification time of `m`, nanoseconds since the epoch.
fn stat_of(m: &fs::Metadata) -> (u64, u128) {
    let ns = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|t| t.as_nanos())
        .unwrap_or(0);
    (m.len(), ns)
}
/// The watched files' stats, and in `ignores` those of the ignore files in
/// the walked folders (`.gitignore`, `.graphicleignore`), whose change
/// reloads the ignore rules (Graphify 0.9.105, #5033).
fn watch_snapshot(root: &Path, ignore: &mut detect::IgnoreState, ignores: &mut Stats) -> Stats {
    const MAX_WATCH_DEPTH: usize = 256;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut out = BTreeMap::new();
    ignores.clear();
    let mut warnings = detect::EncodingWarnings::default();
    while let Some((dir, depth)) = stack.pop() {
        if depth >= MAX_WATCH_DEPTH {
            continue;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for e in entries.flatten() {
            // A link to another machine is not followed (GHSA-g6c9-j4vm-mwq4).
            if crate::fsutil::entry_points_remote(&e) {
                continue;
            }
            let p = e.path();
            let name = e.file_name();
            let name = name.to_string_lossy();
            let is_symlink = e.file_type().is_ok_and(|kind| kind.is_symlink());
            if matches!(name.as_ref(), ".gitignore" | ".graphicleignore")
                && !is_symlink
                && let Ok(m) = fs::symlink_metadata(&p)
                && m.is_file()
            {
                ignores.insert(p.clone(), stat_of(&m));
            }
            if name.starts_with('.') || name == paths::OUT_DIR_NAME.as_str() {
                continue;
            }
            if ignore.predicate(&p, &mut warnings).unwrap_or(false) {
                continue;
            }
            if p.is_dir() {
                if !is_symlink {
                    stack.push((p, depth + 1));
                }
            } else if watched(&p)
                && let Ok(m) = p.metadata()
                && m.is_file()
            {
                let ns = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|t| t.as_nanos())
                    .unwrap_or(0);
                out.insert(p, (m.len(), ns));
            }
        }
    }
    out
}
/// An error when the output folder `out` is, holds, or lies below a link to
/// another machine, or is a link to a folder of other files
/// ([`crate::stored_paths::check_output_folder`]).
fn refuse_output_leading_away(out: &Path) -> Result<()> {
    crate::stored_paths::check_output_folder(out)
}
/// An error when the folder `path` leads to another machine through a link
/// on the way ([`crate::fsutil::chosen_folder_leads_away`]).
fn refuse_folder_leading_away(path: &Path) -> Result<()> {
    if crate::fsutil::chosen_folder_leads_away(path) {
        return Err(format!(
            "{} leads to another machine through a symbolic link; it is not watched or rebuilt",
            path.display()
        )
        .into());
    }
    Ok(())
}
pub fn watch(
    path: &Path,
    debounce: f64,
    stop: &AtomicBool,
    mut announce: impl FnMut(&str),
) -> Result<()> {
    if !debounce.is_finite() || debounce < 0.0 {
        return Err("debounce must be a finite nonnegative number".into());
    }
    crate::stored_paths::choose_folder(path);
    refuse_folder_leading_away(path)?;
    let root = resolved(path);
    refuse_folder_leading_away(&root)?;
    // The output folders the watch reads (its config) and a rebuild or the
    // flag writes: not one that leads to another machine.
    let outs = [
        root.join(paths::OUT_DIR.as_str()),
        path.join(paths::OUT_DIR.as_str()),
    ];
    for out in &outs {
        refuse_output_leading_away(out)?;
    }
    // Building the rules checks tracked paths for links ([`present`]).
    crate::fsutil::forget_link_checks();
    let mut ignore = detect::IgnoreState::new(
        &root,
        &[],
        build_gitignore(&root.join(paths::OUT_DIR.as_str())),
        &mut detect::EncodingWarnings::default(),
    )?;
    // The project's language declarations, reloaded whenever its rc file
    // changes; a change rebuilds and flags semantic re-extraction (0.9.87).
    let rc_path = root.join(crate::rcfile::RC_FILENAME);
    let rc_state = |path: &Path| {
        // A link to another machine is not followed (GHSA-g6c9-j4vm-mwq4):
        // the metadata is the resolved file's own.
        crate::fsutil::local_metadata(path).ok().map(|m| {
            let ns = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|t| t.as_nanos())
                .unwrap_or(0);
            (m.len(), ns)
        })
    };
    crate::rcfile::activate_language_overrides(&root);
    let mut rc_prior = rc_state(&rc_path);
    let mut config_changed = false;
    let new_ignore = |root: &Path| {
        crate::fsutil::forget_link_checks();
        detect::IgnoreState::new(
            root,
            &[],
            build_gitignore(&root.join(paths::OUT_DIR.as_str())),
            &mut detect::EncodingWarnings::default(),
        )
    };
    let mut ignores_prior = Stats::new();
    let mut ignores_next = Stats::new();
    let mut prior = watch_snapshot(&root, &mut ignore, &mut ignores_prior);
    let mut changed = BTreeSet::new();
    let mut last = Instant::now();
    announce(&format!(
        "Watching {} - press Ctrl+C to stop",
        root.display()
    ));
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(500));
        // Checked at each poll: a pull can replace a folder above the
        // watched one (as named or as resolved), or the output folder, with
        // a link to another machine.
        let checked = refuse_folder_leading_away(path)
            .and_then(|()| refuse_folder_leading_away(&root))
            .and_then(|()| {
                outs.iter()
                    .try_for_each(|out| refuse_output_leading_away(out))
            });
        if let Err(error) = checked {
            announce(&error.to_string());
            return Err(error);
        }
        let rc_next = rc_state(&rc_path);
        if rc_next != rc_prior {
            rc_prior = rc_next;
            crate::rcfile::activate_language_overrides(&root);
            config_changed = true;
            last = Instant::now();
        }
        let mut next = watch_snapshot(&root, &mut ignore, &mut ignores_next);
        if ignores_next != ignores_prior {
            // An ignore file changed: rebuild the rules, so a newly ignored
            // folder stops being watched and a newly unignored one starts,
            // without counting either as a change (Graphify 0.9.105, #5033).
            if let Ok(reloaded) = new_ignore(&root) {
                ignore = reloaded;
            }
            next = watch_snapshot(&root, &mut ignore, &mut ignores_next);
            prior = next.clone();
            ignores_prior = ignores_next.clone();
        }
        for p in prior.keys().chain(next.keys()) {
            if prior.get(p) != next.get(p) {
                changed.insert(p.clone());
                last = Instant::now();
            }
        }
        prior = next;
        if (!changed.is_empty() || config_changed) && last.elapsed().as_secs_f64() >= debounce {
            let batch = std::mem::take(&mut changed).into_iter().collect::<Vec<_>>();
            let config_event = std::mem::take(&mut config_changed);
            announce(&format!("{} file(s) changed", batch.len()));
            if config_event || batch_triggers_rebuild(&batch) {
                // Each rebuild is bounded by GRAPHICLE_REBUILD_TIMEOUT, as
                // the hook rebuild is (Graphify 0.9.96, #2173).
                let timeout = crate::hooks_runtime::RebuildTimeout::arm("watch");
                let rebuilt = match timeout {
                    Ok(_guard) => rebuild(path, &RebuildOptions::default()),
                    Err(e) => Err(e),
                };
                match rebuilt {
                    Ok(r) => {
                        for m in r.messages {
                            announce(&m);
                        }
                        announce(&format!("Rebuilt: {} nodes, {} edges", r.nodes, r.edges));
                    }
                    Err(e) => announce(&format!("Rebuild failed: {e}")),
                }
            }
            if config_event || batch_needs_llm_flag(&batch) {
                let flag = notify_only(path)?;
                announce(&format!(
                    "Non-code changes require semantic re-extraction; flag written to {}",
                    flag.display()
                ));
            }
        }
    }
    announce("Stopped.");
    Ok(())
}
pub fn apply_resource_limits() {
    #[cfg(unix)]
    unsafe {
        nix::libc::nice(10);
        if let Ok(raw) = std::env::var("GRAPHICLE_REBUILD_MEMORY_LIMIT_MB") {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return;
            }
            let Some(limit_bytes) = trimmed
                .parse::<u64>()
                .ok()
                .filter(|mb| *mb > 0)
                .and_then(|mb| mb.checked_mul(1024 * 1024))
            else {
                eprintln!(
                    "[graphicle] warning: ignoring invalid GRAPHICLE_REBUILD_MEMORY_LIMIT_MB={trimmed:?}"
                );
                return;
            };
            let limit = nix::libc::rlim_t::try_from(limit_bytes).unwrap_or(nix::libc::rlim_t::MAX);
            #[cfg(target_os = "macos")]
            let which = nix::libc::RLIMIT_DATA;
            #[cfg(not(target_os = "macos"))]
            let which = nix::libc::RLIMIT_AS;
            let mut limits = std::mem::zeroed::<nix::libc::rlimit>();
            if nix::libc::getrlimit(which, &mut limits) == 0 {
                limits.rlim_max = limits.rlim_max.min(limit);
                limits.rlim_cur = limit.min(limits.rlim_max);
                if nix::libc::setrlimit(which, &limits) != 0 {
                    eprintln!(
                        "[graphicle] warning: failed to apply GRAPHICLE_REBUILD_MEMORY_LIMIT_MB={trimmed:?}"
                    );
                }
            }
        }
    }
}
pub fn dispatch(r: &Value) -> Result<Value> {
    let p = |k: &str| PathBuf::from(r[k].as_str().unwrap_or("."));
    let ps = |k: &str| {
        items(r, k)
            .iter()
            .filter_map(Value::as_str)
            .map(PathBuf::from)
            .collect::<Vec<_>>()
    };
    let strings = |k: &str| {
        items(r, k)
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect::<BTreeSet<_>>()
    };
    match r["action"].as_str().unwrap_or("rebuild") {
        "queue" => {
            queue_pending(&p("out"), &ps("paths"))?;
            Ok(Value::Null)
        }
        "drain" => Ok(json!(drain_pending(&p("out")))),
        "merge_changed" => {
            let groups = items(r, "groups")
                .iter()
                .map(|a| {
                    a.as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(PathBuf::from)
                        .collect()
                })
                .collect::<Vec<_>>();
            Ok(json!(merge_changed(&groups)))
        }
        "write_config" => {
            write_config(
                &p("out"),
                &strings("excludes").into_iter().collect::<Vec<_>>(),
                r["gitignore"].as_bool(),
            );
            Ok(Value::Null)
        }
        "read_excludes" => Ok(json!(build_excludes(&p("out")))),
        "read_gitignore" => Ok(json!(build_gitignore(&p("out")))),
        "report_root" => Ok(json!(report_root_label(&p("path")))),
        "candidates" => Ok(json!(changed_candidates(
            &p("path"),
            &p("change_root"),
            &p("watch_root")
        ))),
        "relativize" => {
            let mut v = r["data"].clone();
            relativize(&mut v, &p("root"), r["scope"].as_str().map(Path::new));
            Ok(v)
        }
        "rebase" => {
            let mut v = r["data"].clone();
            rebase(&mut v, &p("source_root"), &p("target_root"));
            Ok(v)
        }
        "stored_paths" => {
            let sp =
                StoredSourcePaths::new(&r["data"], &p("out"), &p("project_root"), &p("watch_root"));
            let sf = r["source"].as_str().unwrap_or("");
            let mut item = json!({"source_file":sf});
            sp.rebase_preserved(&mut item);
            Ok(
                json!({"existing_source_root":sp.existing_source_root,"legacy_watch_relative":sp.legacy_watch_relative,"normalize":sp.normalize(sf),"identity":sp.identity(sf),"in_watch_root":sp.in_watch(sf),"rebased":item}),
            )
        }
        "remote" => Ok(json!(remote(r["source"].as_str().unwrap_or("")))),
        "node_communities" => Ok(json!(node_communities(&r["data"]))),
        "canonical" => Ok(canonical_graph(&r["data"], r["topology"] == true)),
        "check_shrink" => {
            let mut messages = vec![];
            let ok = check_shrink(
                r["force"] == true,
                &r["existing"],
                &r["new"],
                r["had_explicit_deletions"] == true,
                r["rebuilt_sources"]
                    .as_array()
                    .map(|_| strings("rebuilt_sources"))
                    .as_ref(),
                &strings("failed_sources"),
                &strings("deleted_sources"),
                &mut messages,
            );
            Ok(json!({"value": ok, "messages": messages}))
        }
        "queue_full" => {
            queue_pending_full(&p("out"))?;
            Ok(Value::Null)
        }
        "drain_full" => Ok(json!(drain_pending_full(&p("out")))),
        "report_compare" => Ok(json!(report_for_compare(r["text"].as_str().unwrap_or("")))),
        "has_non_code" => Ok(json!(has_non_code(&ps("paths")))),
        "triggers" => Ok(json!(batch_triggers_rebuild(&ps("paths")))),
        "needs_llm" => Ok(json!(batch_needs_llm_flag(&ps("paths")))),
        "notify" => {
            notify_only(&p("path"))?;
            Ok(Value::Null)
        }
        "check_update" => Ok(json!(check_update(&p("path"), &mut vec![]))),
        "pending_update" => Ok(json!(
            p("path")
                .join(paths::OUT_DIR.as_str())
                .join("needs_update")
                .exists()
        )),
        "reconcile" => {
            let mut deleted = strings("deleted_paths");
            let ids = strings("deleted_source_identities");
            let code = ps("code_files");
            let targets = ps("extract_targets");
            let out = p("out");
            let project = p("project_root");
            let watch = p("watch_root");
            let ignore = strings("ignored_always");
            let fullignore = strings("ignored_full");
            let mut messages = vec![];
            let result = crate::watch_reconcile::reconcile(
                &r["existing"],
                r["result"].clone(),
                &mut crate::watch_reconcile::ReconcileOptions {
                    out: &out,
                    project_root: &project,
                    watch_root: &watch,
                    code_files: &code,
                    extract_targets: &targets,
                    full: r["full_rebuild"] == true,
                    deleted_paths: &mut deleted,
                    deleted_identities: &ids,
                },
                |p, full| {
                    ignore.contains(p.to_string_lossy().as_ref())
                        || full && fullignore.contains(p.to_string_lossy().as_ref())
                },
                &mut messages,
            )?;
            Ok(json!({"result":result,"deleted_paths":deleted,"messages":messages}))
        }
        "html" => {
            let mut messages = vec![];
            let action = reconcile_html(&p("out"), &r["data"], &mut messages);
            Ok(json!({"action":action,"messages":messages}))
        }
        "rebuild" => {
            let o =
                serde_json::from_value::<RebuildOptions>(r.clone()).map_err(crate::Error::from)?;
            Ok(serde_json::to_value(rebuild(&p("path"), &o)?).unwrap())
        }
        x => Err(format!("Unknown watch action: {x}").into()),
    }
}

#[cfg(test)]
mod rebuild_lock_tests {
    use super::RebuildLock;

    #[test]
    fn rebuild_lock_serializes_nonblocking_acquirers_cross_platform() {
        let temp = tempfile::tempdir().unwrap();
        let out = temp.path().join(".graphicle");
        let held = RebuildLock::acquire(&out, true).unwrap().unwrap();
        let contents = std::fs::read_to_string(out.join(".rebuild.lock")).unwrap();
        assert_eq!(contents, format!("{}\n", std::process::id()));
        assert!(RebuildLock::acquire(&out, false).unwrap().is_none());
        drop(held);
        // The lock belongs to the open file description. A process another
        // test spawns at this moment holds a copy of the descriptor until it
        // execs (the descriptor is close-on-exec), so the release is observed
        // within a bounded wait rather than instantly.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let reacquired = loop {
            if let Some(lock) = RebuildLock::acquire(&out, false).unwrap() {
                break Some(lock);
            }
            if std::time::Instant::now() >= deadline {
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(reacquired.is_some());
    }

    /// Windows: the lock covers one byte at offset 4096, as Graphify's
    /// `msvcrt.locking` does, so another handle can still read the PID.
    #[cfg(windows)]
    #[test]
    fn rebuild_lock_leaves_the_pid_readable_on_windows() {
        let temp = tempfile::tempdir().unwrap();
        let out = temp.path().join(".graphicle");
        let held = RebuildLock::acquire(&out, false).unwrap().unwrap();
        let other = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(out.join(".rebuild.lock"))
            .unwrap();
        assert!(!crate::win::try_lock_range(&other, 4096, 1).unwrap());
        assert!(crate::win::try_lock_range(&other, 0, 1).unwrap());
        crate::win::unlock_range(&other, 0, 1);
        let contents = std::fs::read_to_string(out.join(".rebuild.lock")).unwrap();
        assert_eq!(contents, format!("{}\n", std::process::id()));
        drop(held);
        assert!(crate::win::try_lock_range(&other, 4096, 1).unwrap());
    }

    /// The pending queue round-trips under its lock (on Windows the lock
    /// needs a handle with read access).
    #[test]
    fn pending_changes_queue_then_drain() {
        let temp = tempfile::tempdir().unwrap();
        let out = temp.path().join(".graphicle");
        let a = std::path::PathBuf::from("a.py");
        let b = std::path::PathBuf::from("b.py");
        super::queue_pending(&out, &[a.clone(), b.clone(), a.clone()]).unwrap();
        assert_eq!(super::drain_pending(&out), vec![a, b]);
        assert!(super::drain_pending(&out).is_empty());
    }
}

#[cfg(test)]
mod canonical_key_tests {
    use super::{canonical_graph_key_owned, canonical_prepared};
    use serde_json::json;

    #[test]
    fn keys_equal_sorting_then_encoding() {
        let node =
            |id: &str, c: i64| json!({"id": id, "label": id, "community": c, "norm_label": id});
        let edge = |s: &str, t: &str| {
            json!({"_src": s, "_tgt": t, "source": "x", "target": "y", "relation": "calls",
                   "confidence_score": 1.0, "meta": {"b": [2, 1], "a": null}})
        };
        let graphs = [
            json!({"directed": true, "built_at_commit": "abc", "graph": {"z": 1, "a": [3, {"k": "v"}]},
                   "nodes": [node("b", 1), node("a", 2), node("b", 1), "stray"],
                   "links": [edge("b", "a"), edge("a", "b"), edge("a", "b")],
                   "hyperedges": [{"id": "h2"}, {"id": "h1", "nodes": ["a", "b"]}]}),
            json!({"nodes": [], "edges": [edge("a", "b")]}),
            json!({"directed": "yes", "nodes": [{"id": "n", "community_name": "c", "x": {"b": 1, "a": [2]}}, 7],
                   "links": [{"_src": null, "_tgt": "t", "source": "s", "target": "t"},
                             {"_src": "s2", "source": "s", "target": "t", "confidence_score": 0.5},
                             {"_tgt": "t3", "relation": "r"}, [1, 2]],
                   "edges": [edge("c", "d")], "hyperedges": "none", "extra": [3, 1, 2]}),
            json!(null),
        ];
        for graph in graphs {
            for topology in [false, true] {
                let expected = crate::extract_normalize::canonical_bytes(&canonical_prepared(
                    graph.clone(),
                    topology,
                ));
                assert_eq!(
                    canonical_graph_key_owned(graph.clone(), topology),
                    expected,
                    "{graph} topology={topology}"
                );
                assert_eq!(
                    super::canonical_graph_key(&graph, topology),
                    expected,
                    "borrowed {graph} topology={topology}"
                );
            }
        }
    }

    /// The digest the rebuild compares stands in for the key: equal exactly
    /// when the keys are, on graphs that differ only in record order, in
    /// ignored fields, and in one field of one record.
    #[test]
    fn digests_agree_with_keys() {
        let base = json!({"directed": true, "built_at_commit": "abc",
            "nodes": [{"id": "a", "label": "a", "community": 1}, {"id": "b", "label": "b"}],
            "links": [{"_src": "a", "_tgt": "b", "source": "x", "target": "y", "relation": "calls",
                       "confidence_score": 1.0}],
            "hyperedges": [{"id": "h", "nodes": ["a", "b"]}]});
        let mut reordered = base.clone();
        reordered["nodes"].as_array_mut().unwrap().reverse();
        reordered["built_at_commit"] = json!("def");
        let mut regrouped = base.clone();
        regrouped["nodes"][0]["community"] = json!(7);
        let mut changed = base.clone();
        changed["links"][0]["relation"] = json!("imports");
        let mut undirected = base.clone();
        undirected.as_object_mut().unwrap().shift_remove("directed");
        let graphs = [
            base,
            reordered,
            regrouped,
            changed,
            undirected,
            json!({}),
            json!(null),
        ];
        for topology in [false, true] {
            for a in &graphs {
                for b in &graphs {
                    assert_eq!(
                        super::canonical_graph_digest(a, topology)
                            == super::canonical_graph_digest(b, topology),
                        super::canonical_graph_key(a, topology)
                            == super::canonical_graph_key(b, topology),
                        "{a} vs {b} topology={topology}"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod labels_file_tests {
    use serde_json::json;

    #[test]
    fn labels_are_sorted_by_community_id_and_end_in_a_newline() {
        // Expected bytes from Python 3.12: json.dumps({str(k): v for k, v in
        // sorted(labels.items())}, ensure_ascii=False, indent=2) + "\n".
        let labels = json!({"10": "Zeta", "2": "Große", "1": "a\"b\\c", "0": "日本 \u{2028}"});
        assert_eq!(
            super::labels_text(&labels).unwrap(),
            "{\n  \"0\": \"日本 \u{2028}\",\n  \"1\": \"a\\\"b\\\\c\",\n  \"2\": \"Große\",\n  \"10\": \"Zeta\"\n}\n"
        );
        assert_eq!(super::labels_text(&json!({})).unwrap(), "{}\n");
    }
}

#[cfg(test)]
mod digest_tests {
    use super::{
        Candidate, GRAPH_VERSION_KEYS, IMPLIED_KEYS, NO_RECORDS, SORTED_ARRAYS,
        canonical_graph_digest, canonical_graph_key_owned, graph_topology_digest, prepared_record,
        record_view, stream_candidate, topology_graph_metadata,
    };
    use serde_json::{Value, json};

    /// `canonical_graph_digest` as written before its entries were hashed
    /// through `digest_entries`: the oracle for its exact value.
    fn digest_oracle(data: &Value, topology: bool) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        let Value::Object(top) = data else {
            h.update(canonical_graph_key_owned(data.clone(), topology));
            return h.finalize().into();
        };
        let directed = json!(data["directed"].as_bool().unwrap_or(false));
        let mut keys = top
            .keys()
            .map(String::as_str)
            .filter(|k| *k != "built_at_commit")
            .collect::<Vec<_>>();
        if !topology {
            keys.extend(IMPLIED_KEYS.into_iter().filter(|k| !top.contains_key(*k)));
        }
        keys.sort_unstable();
        let mut bytes = Vec::new();
        let graph_meta = topology_graph_metadata(data, topology);
        h.update(b"{");
        for (i, k) in keys.into_iter().enumerate() {
            if i > 0 {
                h.update(b",");
            }
            bytes.clear();
            serde_json::to_writer(&mut bytes, k).unwrap();
            bytes.push(b':');
            h.update(&bytes);
            if !topology && k == "directed" {
                bytes.clear();
                crate::extract_normalize::write_canonical(&directed, None, &mut bytes);
                h.update(&bytes);
                continue;
            }
            match top.get(k).unwrap_or(&NO_RECORDS) {
                Value::Array(items) if SORTED_ARRAYS.contains(&k) => {
                    let rewritten = topology && matches!(k, "nodes" | "links" | "edges");
                    let mut digests = items
                        .iter()
                        .filter_map(|item| {
                            let encoded = if rewritten {
                                prepared_record(item, k == "nodes")
                            } else {
                                Some(crate::extract_normalize::canonical_bytes(item))
                            };
                            encoded.map(|e| <[u8; 32]>::from(Sha256::digest(&e)))
                        })
                        .collect::<Vec<_>>();
                    digests.sort_unstable();
                    h.update(b"[");
                    for (j, d) in digests.iter().enumerate() {
                        if j > 0 {
                            h.update(b",");
                        }
                        h.update(d);
                    }
                    h.update(b"]");
                }
                other => {
                    bytes.clear();
                    crate::extract_normalize::write_canonical(
                        graph_meta
                            .as_ref()
                            .filter(|_| k == "graph")
                            .unwrap_or(other),
                        None,
                        &mut bytes,
                    );
                    h.update(&bytes);
                }
            }
        }
        h.update(b"}");
        h.finalize().into()
    }

    /// Graph documents as a rebuild writes and compares them, plus the
    /// unusual shapes the digest still has to encode.
    fn documents() -> Vec<Value> {
        let node = |id: &str, c: i64| {
            json!({"label": id, "file_type": "code", "source_file": "a.rs",
                   "source_location": "L1", "community": c, "community_name": format!("C{c}"),
                   "norm_label": id, "_origin": "ast", "id": id})
        };
        let edge = |s: &str, t: &str, r: &str| {
            json!({"relation": r, "confidence": "EXTRACTED", "source_file": "a.rs",
                   "_src": s, "_tgt": t, "confidence_score": 1.0, "weight": 1.0,
                   "source": t, "target": s})
        };
        assert_eq!(crate::export::GRAPH_VERSION_KEY, "graphicle_version");
        vec![
            json!({"directed": false, "multigraph": false,
                   "graph": {"hyperedges": [{"id": "h", "nodes": ["a", "b"]}],
                             "graphicle_version": "0.1.0", "schema_version": 2},
                   "nodes": [node("a", 0), node("b", 1), node("c", 0)],
                   "links": [edge("a", "b", "calls"), edge("b", "c", "imports"), edge("a", "b", "calls")],
                   "hyperedges": [{"id": "h", "nodes": ["a", "b"]}], "built_at_commit": "abc"}),
            json!({"directed": true, "multigraph": true, "graph": {},
                   "nodes": [node("x", 3), {"id": 5, "label": 1.50}, "stray", {"label": "no id"}],
                   "links": [{"source": "x", "target": 5, "key": 0, "relation": "r"},
                             {"source": 5, "target": "x", "key": "k", "w": [2, {"b": 1, "a": null}]}],
                   "hyperedges": []}),
            json!({"nodes": [], "edges": [edge("a", "b", "calls")], "directed": 1}),
            json!({"nodes": [node("a", 1)], "links": [], "hyperedges": "none", "extra": [3, 1, 2]}),
            json!({"graph": {"graphify_version": "0.9.88"}, "nodes": [node("q", 2)], "links": []}),
        ]
    }

    #[test]
    fn digest_keeps_its_former_value() {
        let mut documents = documents();
        documents.extend([json!({}), json!(null)]);
        for document in &documents {
            for topology in [false, true] {
                assert_eq!(
                    canonical_graph_digest(document, topology),
                    digest_oracle(document, topology),
                    "{document} topology={topology}"
                );
            }
        }
    }

    /// The rebuild's topology digest of a built graph equals the digest of
    /// the node-link document it used to build for the comparison.
    #[test]
    fn topology_digest_of_a_graph_matches_its_document() {
        for document in documents() {
            let edges_key = if document.get("links").is_some() {
                "links"
            } else {
                "edges"
            };
            let Ok(graph) =
                crate::graph::Graph::from_node_link_owned_with_arcs(document.clone(), edges_key)
            else {
                continue;
            };
            let mut topology = graph.to_node_link("links");
            topology["hyperedges"] = graph
                .attributes
                .get("hyperedges")
                .cloned()
                .unwrap_or(json!([]));
            assert_eq!(
                graph_topology_digest(&graph),
                canonical_graph_digest(&topology, true),
                "{document}"
            );
            assert_eq!(
                graph_topology_digest(&graph),
                digest_oracle(&topology, true),
                "{document}"
            );
        }
        let mut graph = crate::graph::Graph::new(false, true);
        graph.attributes = json!("not an object");
        assert_eq!(
            graph_topology_digest(&graph),
            digest_oracle(
                &{
                    let mut t = graph.to_node_link("links");
                    t["hyperedges"] = json!([]);
                    t
                },
                true
            )
        );
        assert!(GRAPH_VERSION_KEYS.contains(&crate::export::GRAPH_VERSION_KEY));
    }

    /// A streamed candidate has the whole document's digest and, per node,
    /// what the shrink check and the HTML read; documents it does not take
    /// whole-record-wise are declined.
    #[test]
    fn streamed_candidate_matches_the_document() {
        for document in documents() {
            let text = serde_json::to_vec(&document).unwrap();
            let Some(Candidate::Streamed {
                full,
                nodes,
                edges_key,
            }) = stream_candidate(&text)
            else {
                assert!(
                    document["hyperedges"].is_string() || !document["nodes"].is_array(),
                    "{document}"
                );
                continue;
            };
            assert_eq!(full, digest_oracle(&document, false), "{document}");
            let records = document["nodes"].as_array().unwrap();
            assert_eq!(nodes.len(), records.len());
            for (facts, record) in nodes.iter().zip(records) {
                assert_eq!(facts.view(), record_view(record));
                assert_eq!(facts.id.to_string(), record["id"].to_string());
            }
            let expected = if document.get("links").is_none() && document.get("edges").is_some() {
                "edges"
            } else {
                "links"
            };
            assert_eq!(edges_key, expected);
        }
        for text in [
            r#"{"nodes":[],"links":[],"links":[]}"#,
            r#"{"nodes":{},"links":[]}"#,
            r#"{"links":[]}"#,
            r#"[]"#,
            r#"{"nodes":[],"links":[]} trailing"#,
            r#"{"nodes":[],"hyperedges":null}"#,
        ] {
            assert!(stream_candidate(text.as_bytes()).is_none(), "{text}");
        }
    }
}

/// `is_resolution_input` (Graphify 0.9.100, #4740; used by 0.9.104, #5017):
/// whether `path` steers JavaScript/TypeScript module resolution. Over
/// approximate on purpose: a false positive only costs a slower update.
pub fn is_resolution_input(path: &Path) -> bool {
    is_js_config_file(path)
        || path.file_name().is_some_and(|name| {
            let name = name.to_string_lossy().to_lowercase();
            name == "package.json" || JS_LOCKFILE_NAMES.contains(&name.as_str())
        })
}
const JS_LOCKFILE_NAMES: [&str; 3] = ["package-lock.json", "pnpm-lock.yaml", "yarn.lock"];
/// `jsconfig.json`, `tsconfig.json` or `tsconfig.<name>.json`.
fn is_js_config_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    name == "jsconfig.json"
        || name
            .strip_prefix("tsconfig")
            .and_then(|rest| rest.strip_suffix(".json"))
            .is_some_and(|mid| {
                mid.is_empty()
                    || (mid.len() > 1 && mid.starts_with('.') && !mid[1..].contains(['/', '\\']))
            })
}
/// `_has_js_workspace_marker` (Graphify 0.9.133, #6200): whether
/// `directory` holds a JS/TS workspace or lock file; `None` when its
/// `package.json` cannot be read, so the caller rebuilds everything.
fn has_js_workspace_marker(directory: &Path) -> Option<bool> {
    if crate::inputs::is_file(&directory.join("pnpm-workspace.yaml"))
        || JS_LOCKFILE_NAMES
            .iter()
            .any(|name| crate::inputs::is_file(&directory.join(name)))
    {
        return Some(true);
    }
    let package = directory.join("package.json");
    if !crate::inputs::is_file(&package) {
        return Some(false);
    }
    let bytes = crate::fsutil::read_local(&package).ok()?;
    let data: Value = serde_json::from_slice(&bytes).ok()?;
    Some(data.as_object()?.contains_key("workspaces"))
}
/// Whether `path` is one of `roots` or inside one.
fn inside_roots(path: &Path, roots: &BTreeSet<PathBuf>) -> bool {
    path.ancestors().any(|dir| roots.contains(dir))
}
/// `_has_cross_root_tsconfig_dep`: whether a tsconfig or jsconfig outside
/// `roots` points into one of them through `extends` or `references`; a file
/// that cannot be read counts as one that does. Graphicle also follows the
/// configurations of the watched tree those name (upstream looks one step
/// ahead), and takes a `references` path as a path, whatever it starts with.
fn has_cross_root_tsconfig_dep(
    code_files: &[PathBuf],
    watch_root: &Path,
    roots: &BTreeSet<PathBuf>,
) -> bool {
    use crate::extractors::{resolution_js::strip_jsonc, resolution_paths::resolve_cached};
    let mut pending = vec![];
    for path in code_files.iter().filter(|p| is_js_config_file(p)) {
        let Ok(config) = resolve_cached(path) else {
            return true;
        };
        if !inside_roots(&config, roots) {
            pending.push(config);
        }
    }
    let mut seen: BTreeSet<PathBuf> = pending.iter().cloned().collect();
    while let Some(config) = pending.pop() {
        let Some(text) = crate::fsutil::read_local(&config)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
        else {
            return true;
        };
        let Some(data) = serde_json::from_str::<Value>(&text)
            .or_else(|_| serde_json::from_str(&strip_jsonc(&text)))
            .ok()
            .filter(Value::is_object)
        else {
            return true;
        };
        let extends: Vec<&str> = match &data["extends"] {
            Value::Array(list) => list.iter().filter_map(Value::as_str).collect(),
            one => one.as_str().into_iter().collect(),
        };
        let references = data["references"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r["path"].as_str());
        let base = config.parent().unwrap_or(Path::new("")).to_path_buf();
        // An `extends` of a scoped package is no path.
        let named = extends.into_iter().filter(|e| !e.starts_with('@'));
        for name in named.chain(references).filter(|r| !r.is_empty()) {
            let Ok(target) = resolve_cached(&base.join(name)) else {
                return true;
            };
            if inside_roots(&target, roots) {
                return true;
            }
            if !target.starts_with(watch_root) {
                continue;
            }
            // `extends` may leave `.json` out; a reference may name a folder.
            let mut with_suffix = target.clone().into_os_string();
            with_suffix.push(".json");
            let next = [
                target.clone(),
                with_suffix.into(),
                target.join("tsconfig.json"),
            ]
            .into_iter()
            .find(|p| crate::inputs::is_file(p));
            if let Some(next) = next {
                let Ok(next) = resolve_cached(&next) else {
                    return true;
                };
                if inside_roots(&next, roots) {
                    return true;
                }
                if next.starts_with(watch_root) && seen.insert(next.clone()) {
                    pending.push(next);
                }
            }
        }
    }
    false
}
/// `_scoped_js_resolution_roots` (Graphify 0.9.133, #6200): the outermost
/// workspace or repository below `watch_root` around each changed JS/TS
/// resolution input, or `None` when the whole graph must be rebuilt.
fn scoped_js_resolution_roots(
    changed: &[PathBuf],
    watch_root: &Path,
    code_files: &[PathBuf],
) -> Option<BTreeSet<PathBuf>> {
    if has_js_workspace_marker(watch_root)? {
        return None;
    }
    let mut roots: BTreeSet<PathBuf> = BTreeSet::new();
    // Whether a folder is a root of its own, asked once however many inputs
    // lie below it.
    let mut marked: BTreeMap<PathBuf, bool> = BTreeMap::new();
    for input in changed {
        let input = crate::extractors::resolution_paths::resolve_cached(input).ok()?;
        let mut current = input
            .parent()
            .filter(|parent| parent.starts_with(watch_root) && *parent != watch_root)?;
        // The outermost marker: a package inside a monorepo re-resolves the
        // whole monorepo, and no sibling repository.
        let mut best = None;
        while current != watch_root {
            let known = marked.get(current).copied();
            let is_root = match known {
                Some(known) => known,
                None => {
                    let found = has_js_workspace_marker(current)?
                        || (crate::inputs::exists(&current.join(".git"))
                            && crate::detect_ignore::find_vcs_root(current).as_deref()
                                == Some(current));
                    marked.insert(current.to_path_buf(), found);
                    found
                }
            };
            if is_root {
                best = Some(current);
            }
            current = current.parent()?;
        }
        roots.insert(best?.to_path_buf());
    }
    if roots.is_empty()
        || (changed.iter().any(|p| is_js_config_file(p))
            && has_cross_root_tsconfig_dep(code_files, watch_root, &roots))
    {
        return None;
    }
    Some(roots)
}
/// `_scoped_js_targets`: the JS/TS files of `code_files` inside `roots`, or
/// `None` when a path cannot be resolved.
fn scoped_js_targets(code_files: &[PathBuf], roots: &BTreeSet<PathBuf>) -> Option<Vec<PathBuf>> {
    let mut targets = vec![];
    for path in code_files {
        if !crate::extractors::models::JS_CACHE_BYPASS_SUFFIXES
            .contains(&crate::rcfile::effective_suffix(path).as_str())
        {
            continue;
        }
        let resolved = crate::extractors::resolution_paths::resolve_cached(path).ok()?;
        if inside_roots(&resolved, roots) {
            targets.push(path.clone());
        }
    }
    Some(targets)
}

#[cfg(all(test, unix))]
mod remote_folder_tests {
    use super::{
        RebuildOptions, check_update, drain_pending, notify_only, queue_pending,
        queue_pending_full, queue_pending_incremental, read_config, rebuild, watch,
        write_flag_config,
    };
    use std::{
        path::{Path, PathBuf},
        sync::atomic::{AtomicBool, Ordering},
        time::{Duration, Instant},
    };

    /// On Unix `//x` is the local path `/x`, spelled as a share.
    fn remote(path: &Path) -> PathBuf {
        PathBuf::from(format!("/{}", path.display()))
    }

    /// 0.1.21 (P7): a watched folder whose parent a pull replaced with a
    /// link to another machine stops the watch at the next poll.
    #[test]
    fn a_watched_folder_that_becomes_a_link_to_another_machine_stops_the_watch() {
        let dir = tempfile::tempdir().unwrap();
        let base = crate::fsutil::resolve_missing(dir.path()).unwrap();
        let app = base.join("pkg/app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("a.py"), "x = 1\n").unwrap();
        let stop = AtomicBool::new(false);
        let started = Instant::now();
        let result = std::thread::scope(|scope| {
            let watching = scope.spawn(|| watch(&app, 0.0, &stop, |_| {}));
            std::thread::sleep(Duration::from_millis(700));
            std::fs::rename(base.join("pkg"), base.join("real")).unwrap();
            std::os::unix::fs::symlink(remote(&base.join("real")), base.join("pkg")).unwrap();
            // A watch that never notices is stopped, and fails the test.
            while !watching.is_finished() && started.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(50));
            }
            stop.store(true, Ordering::Relaxed);
            watching.join().unwrap()
        });
        let error = result.unwrap_err().to_string();
        assert!(error.contains("another machine"), "{error}");
    }

    /// 0.1.21: an output folder holding a link to another machine (one a
    /// repository shipped) is neither locked, queued nor rebuilt.
    #[test]
    fn an_output_folder_holding_a_link_to_another_machine_is_not_rebuilt() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::fsutil::resolve_missing(dir.path()).unwrap();
        std::fs::write(root.join("a.py"), "x = 1\n").unwrap();
        let out = root.join(crate::paths::OUT_DIR.as_str());
        std::fs::create_dir_all(&out).unwrap();
        let elsewhere = root.join("elsewhere");
        std::os::unix::fs::symlink(remote(&elsewhere), out.join("cache")).unwrap();
        let error = rebuild(&root, &RebuildOptions::default())
            .err()
            .expect("refused")
            .to_string();
        assert!(error.contains("another machine"), "{error}");
        assert!(!elsewhere.exists());
        assert!(!out.join(".pending_full").exists());
    }

    /// 0.1.21 review (r3): `watch` refuses an output folder holding a link
    /// to another machine before it reads the folder's config, and the
    /// update flag is neither written nor looked at through such a link.
    #[test]
    fn a_watch_or_flag_does_not_use_an_output_folder_leading_away() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::fsutil::resolve_missing(dir.path()).unwrap();
        std::fs::write(root.join("a.py"), "x = 1\n").unwrap();
        let out = root.join(crate::paths::OUT_DIR.as_str());
        std::fs::create_dir_all(&out).unwrap();
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(
            elsewhere.join("build.json"),
            r#"{"excludes": ["from-elsewhere"]}"#,
        )
        .unwrap();
        std::fs::write(elsewhere.join("needs_update"), "1").unwrap();
        std::os::unix::fs::symlink(
            remote(&elsewhere.join("build.json")),
            out.join(".graphicle_build.json"),
        )
        .unwrap();
        assert_eq!(read_config(&out), serde_json::json!({}));
        let stop = AtomicBool::new(true);
        let error = watch(&root, 0.0, &stop, |_| {}).unwrap_err().to_string();
        assert!(error.contains("another machine"), "{error}");
        std::os::unix::fs::symlink(
            remote(&elsewhere.join("needs_update")),
            out.join("needs_update"),
        )
        .unwrap();
        let mut messages = vec![];
        check_update(&root, &mut messages);
        assert!(messages.is_empty(), "{messages:?}");
        assert!(notify_only(&root).is_err());
    }

    /// 0.1.21 review (r4): the marker files `watch` writes in the output
    /// folder (the update flag, the queued-change files and lock, the root
    /// marker) are not written through a local link the repository shipped
    /// at their names, to `.git/config` or to a file that does not exist yet.
    #[test]
    fn markers_are_not_written_through_local_links_in_the_output_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::fsutil::resolve_missing(dir.path()).unwrap();
        std::fs::write(root.join("a.py"), "x = 1\n").unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let config = root.join(".git/config");
        std::fs::write(&config, "[core]\n").unwrap();
        let out = root.join(crate::paths::OUT_DIR.as_str());
        std::fs::create_dir_all(&out).unwrap();
        let link = |name: &str, target: &Path| {
            let _ = std::fs::remove_file(out.join(name));
            std::os::unix::fs::symlink(target, out.join(name)).unwrap();
        };
        let missing = root.join("not-yet");
        link("needs_update", &config);
        assert!(notify_only(&root).is_err());
        link(".pending_changes", &config);
        assert!(queue_pending(&out, &[root.join("a.py")]).is_err());
        assert!(drain_pending(&out).is_empty());
        link(".pending_full", &missing);
        assert!(queue_pending_full(&out).is_err());
        link(".pending_incremental", &missing);
        assert!(queue_pending_incremental(&out).is_err());
        assert!(!missing.exists());
        std::fs::remove_file(out.join(".pending_changes")).unwrap();
        link(".pending.lock", &missing);
        assert!(queue_pending(&out, &[root.join("a.py")]).is_err());
        assert!(!missing.exists());
        link(".graphicle_build.json", &config);
        write_flag_config(&out, "docs");
        assert!(crate::fsutil::is_link(&out.join(".graphicle_build.json")));
        link(".graphicle_root", &config);
        let outcome = rebuild(
            &root,
            &RebuildOptions {
                acquire_lock: false,
                no_cluster: true,
                ..Default::default()
            },
        );
        assert!(
            !outcome.as_ref().is_ok_and(|result| result.success),
            "{:?}",
            outcome.map(|result| result.messages)
        );
        assert_eq!(std::fs::read_to_string(&config).unwrap(), "[core]\n");
        assert!(!missing.exists());
    }
}
