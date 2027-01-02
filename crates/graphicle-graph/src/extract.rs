// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extract.py
//! Complete native AST corpus extraction and cross-file assembly.
pub mod per_file;
use crate::{
    Result,
    cache::{self, CacheOptions, ExtractionCache},
    extract_languages as languages, extract_members as members, extract_merge as merge,
    extract_normalize as norm, extract_projects as projects, extract_python,
    extractors::{
        self,
        base::is_language_builtin,
        resolution::{self, field, resolved, s},
        resolution_types as types,
    },
    rcfile::effective_suffix,
    record::Attributes,
    resolver_registry::{self, EdgeList, LanguageResolver, Rec, rs},
};
use per_file::{FileRecords, PerFile, PerList, per_dispatch};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtractOptions {
    pub root: Option<PathBuf>,
    pub cache_root: Option<PathBuf>,
    pub parallel: bool,
    pub max_workers: Option<usize>,
    /// Read-only nodes and edges of the unchanged corpus (#2406, #2437); a
    /// JSON `null` is the reference's `None` (watch passes `context or None`).
    #[serde(deserialize_with = "null_as_empty")]
    pub resolution_context_nodes: Vec<Value>,
    #[serde(deserialize_with = "null_as_empty")]
    pub resolution_context_edges: Vec<Value>,
    pub use_cache: bool,
    pub include_intermediate: bool,
    /// Opt-in receiver-aware method resolution for Python, TypeScript/JavaScript
    /// and Go (`extractors::receiver_resolution`). Adds `calls` edges tagged
    /// `receiver_evidence` and an `unresolved_calls` list; the parity default
    /// (`false`) leaves the output byte-identical.
    pub receiver_resolution: bool,
    /// Add exact literal Jest/Vitest test registrations and attribute callback
    /// calls to them. Dynamic/duplicate names stay unresolved. Parity is off.
    pub test_identities: bool,
    /// Precise-mode passes beyond the upstream port's (`extractors::precise_python`).
    /// Defaults to `--precise` / `GRAPHICLE_PRECISE=1`; parity is off.
    pub precise: bool,
    /// Reparse Astro files instead of reading their cached results, after a
    /// JS/TS resolver input changed; the fresh results replace the cached
    /// ones (Graphify 0.9.122, #5533).
    pub refresh_astro_cache: bool,
    /// Files to parse even on an AST cache hit: the unchanged files an
    /// incremental run re-extracts because a neighbour changed, whose cache
    /// entry (keyed on their own content) would replay how their imports
    /// resolved before that change. Fresh results replace the cached ones
    /// (Graphify 0.9.126, #5722).
    pub refresh_paths: Vec<PathBuf>,
    /// Bare ids of sourceless stubs that a file NOT extracted this run holds
    /// salted with its path (a type two files reference, `a_swift_int` /
    /// `b_swift_int`). A stub of the same id from the batch is salted too,
    /// as it would be had both files been extracted together (Graphify
    /// 0.9.127, #5800).
    #[serde(deserialize_with = "null_as_empty_strings")]
    pub resolution_context_stub_ids: Vec<String>,
}
/// Keys of an extraction result that only steer the current run (#2543,
/// #3411). They hold the absolute paths of this run's inputs, so a writer that
/// dumps the raw extraction as graph.json (`--no-cluster`) leaves them out:
/// they put the checkout path and user name into the graph and differ between
/// a first build and a rebuild of the same tree (Graphify 0.9.80).
pub const RUN_ONLY_EXTRACTION_KEYS: [&str; 4] = [
    "extracted_sources",
    "failed_sources",
    "content_failed_sources",
    "skipped_sources",
];
/// The key that marks a file's failed extraction as decided by the file's
/// content: a parse failure, a file over a size limit, an encoding the
/// extractor refuses, or a file the extractor reads and finds nothing in.
/// The same bytes fail the same way on every run, so the early stop of
/// `update` may record such a file (`watch_gate`). A failure without the mark
/// (a read or permission error, a cancelled parse, a grammar that did not
/// load, an extractor's error or panic) may pass on a retry.
pub const CONTENT_FAILURE: &str = "content_failure";
/// `result`, a file's failed extraction, marked as decided by the file's
/// content ([`CONTENT_FAILURE`]).
pub fn content_failure(mut result: Value) -> Value {
    if let Some(object) = result.as_object_mut() {
        object.insert(CONTENT_FAILURE.into(), Value::Bool(true));
    }
    result
}
/// Opt-in precise mode (`--precise` / `GRAPHICLE_PRECISE=1`): resolution passes
/// beyond the upstream port's, which change the graph and so are off by default.
pub static PRECISE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn precise() -> bool {
    PRECISE.load(std::sync::atomic::Ordering::Relaxed)
        || std::env::var("GRAPHICLE_PRECISE").is_ok_and(|v| v == "1")
}
impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            root: None,
            cache_root: None,
            parallel: true,
            max_workers: None,
            resolution_context_nodes: vec![],
            resolution_context_edges: vec![],
            use_cache: true,
            include_intermediate: false,
            receiver_resolution: precise(),
            test_identities: false,
            precise: precise(),
            refresh_astro_cache: false,
            refresh_paths: vec![],
            resolution_context_stub_ids: vec![],
        }
    }
}
/// A stub id list given as JSON `null` is empty.
fn null_as_empty_strings<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<String>, D::Error> {
    Ok(Option::<Vec<String>>::deserialize(deserializer)?.unwrap_or_default())
}
/// A context list given as JSON `null` is empty.
fn null_as_empty<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<Value>, D::Error> {
    Ok(Option::<Vec<Value>>::deserialize(deserializer)?.unwrap_or_default())
}
pub fn get_extractor(path: &Path) -> Option<String> {
    get_extractor_with(path, true)
}
/// [`get_extractor`]; with `sniff_headers` false it answers only "does an
/// extractor own this file" without reading a `.h` (Graphify 0.9.103, #4978):
/// every `.h` dialect has one. Not for picking a grammar: a C++ header asked
/// this way gets the C extractor.
pub fn get_extractor_with(path: &Path, sniff_headers: bool) -> Option<String> {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    if name.ends_with(".blade.php") {
        return Some("blade".into());
    }
    if crate::mcp_ingest::is_mcp_config_path(path) {
        return Some("mcp_config".into());
    }
    // Shopify theme templates, section groups and settings files (inside a
    // theme root) place sections; routed before generic `.json` so a
    // `$schema` key does not send them to the config walker (Graphify
    // 0.9.122, 87ee523d).
    if extractors::shopify_theme_json::is_shopify_theme_json_path(path) {
        return Some("shopify_theme_json".into());
    }
    if crate::manifest_ingest::is_package_manifest_path(path) {
        return Some("package_manifest".into());
    }
    // A project-declared remap (`language.inc=php` in `.graphiclerc`, #2961)
    // wins over every sniff below: a remapped `.h`/`.m` skips the C++/ObjC
    // probes too.
    let real = path
        .file_name()
        .map(|n| crate::path_syntax::suffix(&n.to_string_lossy()).to_string())
        .unwrap_or_default();
    let remapped = effective_suffix(path);
    if remapped != real {
        let dispatch = &merge::CONSTANTS["_DISPATCH"];
        return dispatch[&remapped]
            .as_str()
            .or_else(|| dispatch[remapped.to_lowercase()].as_str())
            .map(str::to_string);
    }
    let ext = languages::suffix(path);
    if ext == ".h" && !sniff_headers {
        return merge::CONSTANTS["_DISPATCH"][".h"]
            .as_str()
            .map(str::to_string);
    }
    if ext == ".h" {
        if header_kind(path, true) {
            return Some("objc".into());
        }
        // A header of Foundation enum typedefs only is Objective-C; checked
        // before the C++ markers, which prose in a comment can hold too
        // (Graphify 0.9.131, #6114).
        if foundation_enum_header(path) {
            return Some("objc".into());
        }
        if header_kind(path, false) {
            return Some("cpp".into());
        }
    }
    if ext == ".m" && !header_kind(path, true) {
        return None;
    }
    if ext.is_empty()
        && let Some(interp) = crate::detect_types::shebang_interpreter(path)
    {
        return merge::CONSTANTS["_SHEBANG_DISPATCH"][interp]
            .as_str()
            .map(str::to_string);
    }
    // Opt-in beyond the upstream port: reStructuredText pages (`--docs`).
    if extractors::rst::enabled()
        && (ext == ".rst" || (ext == ".txt" && extractors::rst::is_sphinx_txt(path)))
    {
        return Some("rst".into());
    }
    merge::CONSTANTS["_DISPATCH"][ext]
        .as_str()
        .map(str::to_string)
}
pub fn header_kind(path: &Path, objc: bool) -> bool {
    let Ok(bytes) = extractors::parse_cache::read(path) else {
        return false;
    };
    let source = String::from_utf8_lossy(&bytes[..bytes.len().min(256 * 1024)]);
    let markers: &[&str] = if objc {
        &[
            "@interface",
            "@protocol",
            "@implementation",
            "@import",
            "#import",
        ]
    } else {
        // `extern "C"` (0.9.93, #4526): a C-API header guarded by
        // `#ifdef __cplusplus`, whose linkage block the C grammar rejects.
        &[
            "class ",
            "namespace ",
            "template",
            "::",
            "public:",
            "private:",
            "protected:",
            "extern \"C\"",
        ]
    };
    markers.iter().any(|m| source.contains(m))
}
/// `b"NS_" in head and _is_foundation_enum_header(head)` over the same
/// sniffed head as [`header_kind`].
pub fn foundation_enum_header(path: &Path) -> bool {
    let Ok(bytes) = extractors::parse_cache::read(path) else {
        return false;
    };
    let head = &bytes[..bytes.len().min(256 * 1024)];
    head.windows(3).any(|w| w == b"NS_") && extractors::objc::is_foundation_enum_header(head)
}
/// `_redact_rationale_labels` (Graphify 0.9.97): credential shapes are
/// redacted from every rationale label, on every extractor's output and
/// before it is cached, not only where an extractor redacts its own.
fn redact_rationale_labels(mut result: Value) -> Value {
    if let Some(nodes) = result.get_mut("nodes").and_then(Value::as_array_mut) {
        for node in nodes {
            if node["file_type"] == "rationale"
                && let Some(label) = node["label"].as_str()
            {
                let redacted = crate::security::redact_secrets(label);
                if redacted != label {
                    node["label"] = Value::String(redacted);
                }
            }
        }
    }
    result
}
/// Blank a path field of a file's records that names another machine and
/// may not be looked at ([`crate::fsutil::may_look_at`]), such as a project
/// reference resolved to `\\host\share\x.csproj`: the reference stays in the
/// graph as text, but no later pass, cache check or reader opens the path
/// (GHSA-g6c9-j4vm-mwq4).
pub(crate) fn strip_remote_paths(mut value: Value) -> Value {
    const KEYS: [&str; 4] = ["source_file", "target_file", "target_path", "origin_file"];
    let refused = |text: &str| {
        let path = Path::new(text);
        crate::fsutil::is_unc_like(path) && !crate::fsutil::may_look_at(path)
    };
    if let Some(map) = value.as_object_mut() {
        for items in map.values_mut().filter_map(Value::as_array_mut) {
            for item in items.iter_mut().filter_map(Value::as_object_mut) {
                for key in KEYS {
                    if item.get(key).and_then(Value::as_str).is_some_and(refused) {
                        item.insert(key.into(), Value::String(String::new()));
                    }
                }
            }
        }
    }
    value
}
/// One file's extraction result, on a thread with the parse stack
/// ([`crate::par::with_parse_stack`]): here on an extraction worker, on a
/// thread of its own for any other caller.
pub fn extract_file(path: &Path, root: Option<&Path>) -> Value {
    crate::par::with_parse_stack(|| extract_file_here(path, root))
}

fn extract_file_here(path: &Path, root: Option<&Path>) -> Value {
    let _markdown_root = extractors::markdown::enter_scan_root(root);
    let _python_root = extractors::engine::enter_scan_root(root);
    let _handoff = extractors::parse_cache::HandoffScope::begin();
    let Some(kind) = get_extractor(path) else {
        return json!({"nodes":[],"edges":[]});
    };
    let too_deep = extractors::base::TooDeepScope::begin(path);
    let time = extractors::base::FileTime::begin(path);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match kind.as_str() {
        "mcp_config" => Ok(crate::mcp_ingest::extract_mcp_config(path)),
        "package_manifest" => crate::manifest_ingest::extract_package_manifest(path),
        "robot" => Ok(extractors::robot::extract_robot(path)),
        "css" => Ok(extractors::css::extract_css(path)),
        "ocaml" => Ok(extractors::ocaml::extract_ocaml(path)),
        "yaml" => Ok(extractors::yaml_config::extract_yaml(path)),
        "rst" => extractors::rst::extract_rst(path),
        "lazarus_package" | "slnx" | "csproj" | "xaml" => {
            Ok(projects::extract_project(path, &kind, root))
        }
        _ => {
            if extractors::LANGUAGE_EXTRACTORS.contains_key(kind.as_str()) {
                extractors::extract(&kind, path)
            } else {
                Ok(languages::extract_language(path, &kind))
            }
        }
    }));
    drop(time);
    // A tree nested deeper than the extractors walk was refused: the file is
    // skipped whatever the extractor made of the refusal (upstream's
    // RecursionError skip).
    if too_deep.take().is_some() {
        log::warn!(
            "skipped {}: its syntax tree nests deeper than {} levels (recursion limit exceeded)",
            path.display(),
            extractors::base::MAX_TREE_DEPTH
        );
        return content_failure(
            json!({"nodes":[],"edges":[],"error":extractors::base::TOO_DEEP_ERROR}),
        );
    }
    match result {
        Ok(Ok(value)) => strip_remote_paths(redact_rationale_labels(value)),
        Ok(Err(e)) => {
            log::warn!("skipped {}: {e}", path.display());
            json!({"nodes":[],"edges":[],"error":e})
        }
        Err(cause) if cause.is::<extractors::base::TookTooLong>() => {
            log::warn!(
                "skipped {}: reading it takes too long (deeply nested or unfinished code)",
                path.display()
            );
            content_failure(
                json!({"nodes":[],"edges":[],"error":"reading the file takes too long"}),
            )
        }
        Err(_) => json!({"nodes":[],"edges":[],"error":"native extraction failed"}),
    }
}
pub fn collect_files(
    target: &Path,
    follow_symlinks: bool,
    root: Option<&Path>,
) -> Result<Vec<PathBuf>> {
    let containment = resolved(root.unwrap_or(target));
    let inside = |p: &Path| resolved(p).starts_with(&containment);
    if target.is_file() {
        return Ok(if inside(target) {
            vec![target.to_path_buf()]
        } else {
            vec![]
        });
    }
    let root = root.unwrap_or(target);
    let mut warnings = crate::detect_ignore::EncodingWarnings::default();
    let patterns = crate::detect_ignore::load_ignore_file(root, true, &mut warnings)?;
    let negation = patterns.iter().any(|(_, p)| p.starts_with('!'));
    let mut cache = HashMap::new();
    // A link is judged by the file it leads to as well as by its own name: a
    // secret file or an ignored one does not come in through it.
    let mut hidden_cache = HashMap::new();
    let real_root = resolved(root);
    let mut hidden_target = |path: &Path| {
        let real = resolved(path);
        let Ok(rel) = real.strip_prefix(&real_root) else {
            return crate::detect_types::is_sensitive(&real);
        };
        let real = root.join(rel);
        if real == path {
            return false;
        }
        let on_disk = crate::detect::as_on_disk(&real, root);
        std::iter::once(real).chain(on_disk).any(|real| {
            crate::detect_types::is_sensitive(&real)
                || crate::detect_ignore::is_ignored(&real, root, &patterns, &mut hidden_cache)
        })
    };
    let mut dirs = vec![(target.to_path_buf(), BTreeSet::new())];
    let mut files = vec![];
    if !follow_symlinks
        && target
            .components()
            .any(|p| crate::detect_types::is_noise_dir(&p.as_os_str().to_string_lossy(), None))
    {
        return Ok(files);
    }
    const MAX_WALK_DEPTH: usize = 256;
    while let Some((dir, mut ancestors)) = dirs.pop() {
        if ancestors.len() >= MAX_WALK_DEPTH {
            continue;
        }
        let real = resolved(&dir);
        if !ancestors.insert(real.clone()) {
            continue;
        }
        if dir.is_symlink() {
            let parent = resolved(dir.parent().unwrap_or(Path::new(".")));
            if parent == real || parent.starts_with(&real) {
                continue;
            }
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            // A link to another machine is not followed (GHSA-g6c9-j4vm-mwq4).
            if crate::fsutil::entry_points_remote(&entry) {
                continue;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                if crate::detect_types::is_noise_dir(&name, Some(&dir)) {
                    continue;
                }
                if path.is_symlink() && (!follow_symlinks || !inside(&path)) {
                    continue;
                }
                if !follow_symlinks
                    && !negation
                    && crate::detect_ignore::is_ignored(&path, root, &patterns, &mut cache)
                {
                    continue;
                }
                dirs.push((path, ancestors.clone()));
            } else if path.is_file()
                && merge::CONSTANTS["_DISPATCH"]
                    .get(languages::suffix(&path))
                    .is_some()
                && !crate::detect_ignore::is_ignored(&path, root, &patterns, &mut cache)
                && !crate::detect_types::is_installed_rule_file(&path)
                && inside(&path)
                && !((follow_symlinks || path.is_symlink()) && hidden_target(&path))
            {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}
fn default_root(paths: &[PathBuf]) -> PathBuf {
    if paths.len() == 1 {
        return paths[0].parent().unwrap_or(Path::new(".")).to_path_buf();
    }
    let Some(first) = paths.first() else {
        return PathBuf::from(".");
    };
    let parts = first.components().collect::<Vec<_>>();
    let n = (0..parts.len())
        .take_while(|i| {
            paths
                .iter()
                .all(|p| p.components().nth(*i) == Some(parts[*i]))
        })
        .count();
    if n == 0 {
        PathBuf::from(".")
    } else {
        parts[..n].iter().collect()
    }
}
fn run_defaults(
    paths: &[PathBuf],
    per: &mut PerList,
    nodes: &mut Vec<Value>,
    edges: &mut EdgeList,
) {
    register_resolvers();
    for warning in resolver_registry::run_language_resolvers_on(paths, per, nodes, edges, None) {
        log::warn!("{}", warning.message);
    }
}
/// Register a member pass written once over [`PerFile`] results and [`Rec`]
/// edges together with its record-native form: the JSON entry runs `$body`
/// on JSON lists, the native one on the lists as assembly holds them
/// (`$per` is the per-file slice, `$nodes` the nodes, `$edges` the edges).
macro_rules! member_pass {
    ($name:expr, $ext:expr, |$per:ident, $nodes:ident, $edges:ident| $body:expr) => {{
        let resolve: Arc<resolver_registry::Resolve> = Arc::new(
            move |per: &mut Vec<Value>, $nodes: &mut Vec<Value>, $edges: &mut Vec<Value>| {
                let $per = &per[..];
                $body;
                Ok(())
            },
        );
        let records: Arc<resolver_registry::ResolveRecords> = Arc::new(
            move |per: &mut PerList, $nodes: &mut Vec<Value>, $edges: &mut Vec<Attributes>| {
                #[cfg(test)]
                crate::extract_members::NATIVE_RUNS.with(|runs| runs.borrow_mut().push($name));
                per_dispatch!(per, per => {
                    let $per = &per[..];
                    $body;
                });
                Ok(())
            },
        );
        resolver_registry::register_native(
            LanguageResolver {
                name: $name.into(),
                suffixes: $ext.iter().map(|s| s.to_string()).collect(),
                resolve,
            },
            records,
        );
    }};
}
pub fn register_resolvers() {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    REGISTERED.get_or_init(|| {
        let add = |name: &str, ext: &[&str], f: Arc<resolver_registry::Resolve>| {
            resolver_registry::register(LanguageResolver {
                name: name.into(),
                suffixes: ext.iter().map(|s| s.to_string()).collect(),
                resolve: f,
            });
        };
        add(
            "terraform_modules",
            &[".tf"],
            Arc::new(|p, n, e| {
                extractors::terraform::resolve_terraform_modules(p, n, e);
                Ok(())
            }),
        );
        // The member passes read the per-file results and the edges in
        // either form, so none of them turns assembly's lists back to JSON.
        for (name, lang, ext) in [
            ("swift_member_calls", "swift", vec![".swift"]),
            ("python_member_calls", "python", vec![".py"]),
        ] {
            member_pass!(name, ext, |p, n, e| members::resolve_members(lang, p, n, e));
        }
        add(
            "ruby_member_calls",
            &[".rb", ".rake"],
            Arc::new(|p, n, e| crate::ruby_resolution::resolve_ruby_member_calls(p, n, e)),
        );
        for (name, lang, ext) in [
            (
                "typescript_member_calls",
                "typescript",
                // Every suffix the TS/JS extractors claim, so a pure-ESM
                // (`.mjs`) repo still activates the resolver.
                vec![".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"],
            ),
            (
                "cpp_member_calls",
                "cpp",
                vec![
                    ".cpp", ".cc", ".cxx", ".hpp", ".cu", ".cuh", ".metal", ".h", ".ino",
                ],
            ),
            ("objc_member_calls", "objc", vec![".m", ".mm", ".h"]),
            ("csharp_member_calls", "csharp", vec![".cs"]),
        ] {
            member_pass!(name, ext, |p, n, e| members::resolve_members(lang, p, n, e));
        }
        // C# extension-method calls, after the nominal pass so an instance
        // member has already won (Graphify 0.9.105, #4828).
        member_pass!("csharp_extension_calls", [".cs"], |p, n, e| {
            members::csharp_extension_calls(p, n, e)
        });
        for (name, lang, ext) in [
            ("java_member_calls", "java", vec![".java"]),
            ("php_member_calls", "php", vec![".php"]),
        ] {
            member_pass!(name, ext, |p, n, e| members::resolve_members(lang, p, n, e));
        }
        member_pass!("rust_self_member_calls", [".rs"], |p, n, e| {
            members::rust_self_calls(p, n, e)
        });
        // Rust associated functions called across files (Graphify 0.9.132,
        // #6195).
        member_pass!("rust_associated_fn_calls", [".rs"], |p, n, e| {
            members::rust_associated_fn_calls(p, n, e)
        });
        // Calls on a trait object, and the calls written as a path that
        // stay without an edge (#133).
        member_pass!("rust_trait_object_calls", [".rs"], |p, n, e| {
            members::rust_trait_object_calls(p, n, e)
        });
        member_pass!("rust_unlinked_calls", [".rs"], |p, n, e| {
            members::rust_unlinked_calls(p, n, &e[..])
        });
        add(
            "vbnet_partial_calls",
            &[".vb"],
            Arc::new(|p, n, e| {
                extractors::vbnet::resolve_vbnet_partial_calls(p, n, e);
                Ok(())
            }),
        );
        add(
            "r_sourced_calls",
            &[".r", ".R"],
            Arc::new(|p, n, e| {
                extractors::r::resolve_r_sourced_calls(p, n, e);
                Ok(())
            }),
        );
        // Both cases, as for R: the gate compares suffixes as written, and
        // mainframe source often comes as `PROG.CBL` with `BOOK.CPY`.
        add(
            "cobol_copybook_performs",
            &[
                ".cbl", ".cob", ".cobol", ".cpy", ".CBL", ".COB", ".COBOL", ".CPY",
            ],
            Arc::new(|p, n, e| {
                extractors::cobol::resolve_cobol_copybook_performs(p, n, e);
                Ok(())
            }),
        );
        add(
            "solidity_type_references",
            &[".sol"],
            Arc::new(|p, n, e| {
                extractors::solidity::resolve_solidity_type_references(p, n, e);
                Ok(())
            }),
        );
        // After the type pass: it walks the `inherits` edges that pass binds
        // (0.9.92, #4379).
        add(
            "solidity_inherited_calls",
            &[".sol"],
            Arc::new(|p, n, e| {
                extractors::solidity::resolve_solidity_inherited_calls(p, n, e);
                Ok(())
            }),
        );
        add(
            "erlang_remote_calls",
            &[".erl", ".hrl", ".escript"],
            Arc::new(|p, n, e| {
                extractors::erlang::resolve_erlang_remote_calls(p, n, e);
                Ok(())
            }),
        );
        member_pass!("elixir_import_targets", [".ex", ".exs"], |_p, n, e| {
            members::elixir_imports(n, e)
        });
        member_pass!("elixir_qualified_calls", [".ex", ".exs"], |p, n, e| {
            members::elixir_qualified_calls(p, n, e)
        });
        // Pascal base classes retargeted to their declaration before the
        // inherited-call pass walks the chain (Graphify 0.9.112).
        add(
            "pascal_base_classes",
            crate::pascal_resolution::PASCAL_SUFFIXES,
            Arc::new(|p, n, e| {
                crate::pascal_class_resolution::resolve_pascal_base_classes(p, n, e)
            }),
        );
        add(
            "pascal_inherited_calls",
            &[".pas", ".pp", ".dpr", ".dpk", ".inc"],
            Arc::new(|p, n, e| crate::pascal_resolution::resolve_pascal_inherited_calls(p, n, e)),
        );
        // Pascal calls through a global object (Graphify 0.9.112, #3101).
        add(
            "pascal_singleton_calls",
            crate::pascal_resolution::PASCAL_SUFFIXES,
            Arc::new(|p, n, e| {
                crate::pascal_singleton_resolution::resolve_pascal_singleton_calls(p, n, e)
            }),
        );
        // A Delphi or Lazarus form linked to the unit that implements it
        // (Graphify 0.9.112).
        add(
            "dfm_form_handlers",
            &[".dfm", ".lfm"],
            Arc::new(|p, n, e| crate::dfm_resolution::resolve_dfm_handlers(p, n, e)),
        );
        member_pass!("kotlin_qualified_calls", [".kt", ".kts"], |p, n, e| {
            members::qualified_calls("kotlin", p, n, e)
        });
        // Kotlin calls on enum constants (Graphify 0.9.132, #6188).
        member_pass!("kotlin_enum_constant_calls", [".kt", ".kts"], |p, n, e| {
            members::kotlin_enum_constant_calls(p, n, e)
        });
        member_pass!("kotlin_member_calls", [".kt", ".kts"], |p, n, e| {
            members::kotlin_members(p, n, e)
        });
        // Go receiver-typed member calls (`g.Greet()` on a type declared in
        // another file); the shared pass skips member calls.
        member_pass!("go_member_calls", [".go"], |p, n, e| {
            members::go_members(p, n, e)
        });
        member_pass!("csharp_qualified_calls", [".cs"], |p, n, e| {
            members::qualified_calls("csharp", p, n, e)
        });
        // C# constructors (`new X(a, b)`, `: base(...)`, `: this(...)`): the
        // overload that runs, picked by argument count once the constructed
        // type is bound; after csharp_qualified_calls so every `new` has its
        // type edge (Graphify 0.9.104, #5054).
        member_pass!("csharp_constructor_calls", [".cs"], |p, n, e| {
            members::csharp_constructor_calls(p, n, e)
        });
        add(
            "csharp_interface_dispatch",
            &[".cs"],
            Arc::new(|p, n, e| crate::csharp_dispatch::resolve_csharp_interface_dispatch(p, n, e)),
        );
        add(
            "swift_protocol_dispatch",
            &[".swift"],
            Arc::new(|p, n, e| crate::swift_dispatch::resolve_swift_protocol_dispatch(p, n, e)),
        );
        // `Cart.new()` and `std.num.by_key()`: the type's method and the
        // namespace's function (Graphify 0.9.137).
        add(
            "blood_dispatch",
            &[".blood"],
            Arc::new(|p, n, e| crate::blood_dispatch::resolve_blood_dispatch_calls(p, n, e)),
        );
        // Go interfaces are satisfied implicitly: the implementers are inferred
        // from method sets (Graphify 0.9.102).
        add(
            "go_interface_dispatch",
            &[".go"],
            Arc::new(|p, n, e| crate::go_dispatch::resolve_go_interface_dispatch(p, n, e)),
        );
        // Kotlin interfaces dispatch to their implementers as C# and Swift
        // ones do (Graphify 0.9.114).
        add(
            "kotlin_interface_dispatch",
            &[".kt", ".kts"],
            Arc::new(|p, n, e| crate::kotlin_dispatch::resolve_kotlin_interface_dispatch(p, n, e)),
        );
        // Java interfaces too (Graphify 0.9.126, #5323).
        add(
            "java_interface_dispatch",
            &[".java"],
            Arc::new(|p, n, e| crate::java_dispatch::resolve_java_interface_dispatch(p, n, e)),
        );
        add(
            "markdown_mentions",
            &[".md", ".mdx", ".qmd", ".skill", ".rst", ".txt"],
            Arc::new(|p, n, e| {
                crate::markdown_resolution::resolve_markdown_mentions(p, n, e);
                Ok(())
            }),
        );
        // These passes also run on the per-file results and the edges in
        // whichever form assembly holds them, so neither list converts for
        // them; each is the JSON pass above, written once over both forms.
        for (name, any) in [
            (
                "terraform_modules",
                resolver_registry::any_form!(|p, n, e| {
                    extractors::terraform::resolve_terraform_modules_any(p, n, e);
                    Ok(())
                }),
            ),
            (
                "ruby_member_calls",
                resolver_registry::any_form!(|p, n, e| {
                    crate::ruby_resolution::resolve_ruby_member_calls_any(p, n, e)
                }),
            ),
            (
                "vbnet_partial_calls",
                resolver_registry::any_form!(|p, n, e| {
                    extractors::vbnet::resolve_vbnet_partial_calls_any(p, n, e);
                    Ok(())
                }),
            ),
            (
                "r_sourced_calls",
                resolver_registry::any_form!(|p, n, e| {
                    extractors::r::resolve_r_sourced_calls_any(p, n, e);
                    Ok(())
                }),
            ),
            (
                "cobol_copybook_performs",
                resolver_registry::any_form!(|p, n, e| {
                    extractors::cobol::resolve_cobol_copybook_performs_any(p, n, e);
                    Ok(())
                }),
            ),
            (
                "solidity_type_references",
                resolver_registry::any_form!(|p, n, e| {
                    extractors::solidity::resolve_solidity_type_references_any(p, n, e);
                    Ok(())
                }),
            ),
            (
                "solidity_inherited_calls",
                resolver_registry::any_form!(|p, n, e| {
                    extractors::solidity::resolve_solidity_inherited_calls_any(p, n, e);
                    Ok(())
                }),
            ),
            (
                "erlang_remote_calls",
                resolver_registry::any_form!(|p, n, e| {
                    extractors::erlang::resolve_erlang_remote_calls_any(p, n, e);
                    Ok(())
                }),
            ),
            (
                "pascal_base_classes",
                resolver_registry::any_form!(|p, n, e| {
                    crate::pascal_class_resolution::resolve_pascal_base_classes_any(p, n, e)
                }),
            ),
            (
                "pascal_inherited_calls",
                resolver_registry::any_form!(|p, n, e| {
                    crate::pascal_resolution::resolve_pascal_inherited_calls_any(p, n, e)
                }),
            ),
            (
                "pascal_singleton_calls",
                resolver_registry::any_form!(|p, n, e| {
                    crate::pascal_singleton_resolution::resolve_pascal_singleton_calls_any(p, n, e)
                }),
            ),
            (
                "dfm_form_handlers",
                resolver_registry::any_form!(|p, n, e| {
                    crate::dfm_resolution::resolve_dfm_handlers_any(p, n, e)
                }),
            ),
            (
                "csharp_interface_dispatch",
                resolver_registry::any_form!(|p, n, e| {
                    crate::csharp_dispatch::resolve_csharp_interface_dispatch_any(p, n, e)
                }),
            ),
            (
                "swift_protocol_dispatch",
                resolver_registry::any_form!(|p, n, e| {
                    crate::swift_dispatch::resolve_swift_protocol_dispatch_any(p, n, e)
                }),
            ),
            (
                "blood_dispatch",
                resolver_registry::any_form!(|p, n, e| {
                    crate::blood_dispatch::resolve_blood_dispatch_calls_any(p, n, e)
                }),
            ),
            (
                "go_interface_dispatch",
                resolver_registry::any_form!(|p, n, e| {
                    crate::go_dispatch::resolve_go_interface_dispatch_any(p, n, e)
                }),
            ),
            (
                "kotlin_interface_dispatch",
                resolver_registry::any_form!(|p, n, e| {
                    crate::kotlin_dispatch::resolve_kotlin_interface_dispatch_any(p, n, e)
                }),
            ),
            (
                "java_interface_dispatch",
                resolver_registry::any_form!(|p, n, e| {
                    crate::java_dispatch::resolve_java_interface_dispatch_any(p, n, e)
                }),
            ),
            (
                "markdown_mentions",
                resolver_registry::any_form!(|p, n, e| {
                    crate::markdown_resolution::resolve_markdown_mentions_any(p, n, e);
                    Ok(())
                }),
            ),
        ] {
            resolver_registry::attach_any_form(name, any);
        }
    });
}
/// Which inputs an [`extract_with_report`] run actually re-parsed.
///
/// Incremental builds are sound by construction: unchanged files come from
/// the extraction cache as the per-file records they produced when last
/// parsed, changed files are re-extracted, and the whole set goes through the
/// same cross-file `assemble` as a cold build. The result therefore equals a
/// full rebuild; the report only says how much parsing that took.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ExtractReport {
    /// Files re-extracted this run (cache miss, cache disabled or bypassed).
    pub changed: Vec<PathBuf>,
    /// Files whose per-file records were served from the extraction cache.
    pub unchanged: usize,
    /// Files with no extractor.
    pub unsupported: usize,
}

pub fn extract(paths: &[PathBuf], options: &ExtractOptions) -> Result<Value> {
    extract_with_report(paths, options).map(|(value, _)| value)
}

/// Rebuild every attribute map of a per-file record at its exact size.
///
/// Records arrive from `json!` builders and the JSON parser, whose maps grow
/// by doubling; with hundreds of thousands of small records the slack is a
/// sizeable share of the resident set. Rebuilding preserves key order.
pub(crate) fn tighten(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let mut tight = serde_json::Map::with_capacity(map.len());
            for (key, mut inner) in std::mem::take(map) {
                tighten(&mut inner);
                tight.insert(key, inner);
            }
            *map = tight;
        }
        Value::Array(items) => {
            items.iter_mut().for_each(tighten);
            items.shrink_to_fit();
        }
        _ => {}
    }
}
/// The most runs over a part of the files that [`isolated`] makes to find the
/// files a pass fails on.
const MAX_ISOLATION_RUNS: usize = 200;

/// `run` over `paths` on a thread with the parse stack, where the passes over
/// all files run too: they walk syntax trees as the extractors do, and a
/// library caller's thread may have 2 MiB. When the system refuses that
/// thread the run fails.
///
/// One file does not fail the run for the others. A panic while a file is
/// extracted is caught at the file ([`extract_file`]); one in a pass over all
/// files is caught here, the files it happens with are found by running
/// halves of the list, and the run is made again without them. `failed` adds
/// them to its result's failed sources.
fn isolated<T: Send>(
    paths: &[PathBuf],
    options: &ExtractOptions,
    run: impl Fn(&[PathBuf], &ExtractOptions) -> Result<T> + Sync,
    failed: impl Fn(&mut T, &[PathBuf]) + Sync,
) -> Result<T> {
    let caught = |paths: &[PathBuf]| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(paths, options))).ok()
    };
    crate::par::try_with_parse_stack(|| {
        if let Some(result) = caught(paths) {
            return result;
        }
        let without = || -> Option<Result<T>> {
            let mut runs = 0;
            let mut culprits: Vec<PathBuf> = Vec::new();
            let mut suspects = vec![paths.to_vec()];
            while let Some(group) = suspects.pop() {
                if let [path] = &group[..] {
                    culprits.push(path.clone());
                    continue;
                }
                let (left, right) = group.split_at(group.len() / 2);
                let before = suspects.len();
                for half in [left, right] {
                    runs += 1;
                    if runs > MAX_ISOLATION_RUNS {
                        return None;
                    }
                    if !half.is_empty() && caught(half).is_none() {
                        suspects.push(half.to_vec());
                    }
                }
                // It takes files of both halves: no file alone is at fault.
                if suspects.len() == before {
                    return None;
                }
            }
            for path in &culprits {
                log::warn!(
                    "skipped {}: a pass over all files failed on it",
                    path.display()
                );
            }
            let rest = paths
                .iter()
                .filter(|path| !culprits.contains(path))
                .cloned()
                .collect::<Vec<_>>();
            let mut result = caught(&rest)?;
            if let Ok(value) = &mut result {
                failed(value, &culprits);
            }
            Some(result)
        };
        without().unwrap_or_else(|| {
            Err(crate::Error::Internal(
                "A pass over the extracted files failed".into(),
            ))
        })
    })
    .map_err(crate::Error::from)?
}
/// Add `paths` to the failed sources of `extraction`.
fn add_failed_sources(extraction: &mut Value, paths: &[PathBuf]) {
    if let Some(failed) = extraction["failed_sources"].as_array_mut() {
        failed.extend(paths.iter().map(|path| json!(path.to_string_lossy())));
    }
}

/// [`extract`] plus the [`ExtractReport`] describing the cache traffic.
pub fn extract_with_report(
    paths: &[PathBuf],
    options: &ExtractOptions,
) -> Result<(Value, ExtractReport)> {
    isolated(paths, options, extract_here, |(extraction, _), failed| {
        add_failed_sources(extraction, failed)
    })
}

fn extract_here(paths: &[PathBuf], options: &ExtractOptions) -> Result<(Value, ExtractReport)> {
    let root = resolved(
        options
            .root
            .as_deref()
            .or(options.cache_root.as_deref())
            .unwrap_or(&default_root(paths)),
    );
    if let Some(retry) = cpp_reconcile_inputs(paths, options, &root) {
        return extract_here(&retry.0, &retry.1);
    }
    let _sources = extractors::parse_cache::RunScope::begin();
    extractors::resolution_js::clear();
    extractors::markdown::clear_link_index_cache();
    let _scan = crate::fsutil::begin_scan(&root);
    let started = std::time::Instant::now();
    let (per, report) = records_list(paths, options, paths)?;
    if let Some(retry) = cpp_reconcile_additions(&per, paths, options, &root) {
        drop((per, _scan, _sources));
        return extract_here(&retry.0, &retry.1);
    }
    if std::env::var("GRAPHICLE_WATCH_TIMING").is_ok_and(|v| v == "1")
        && !options.resolution_context_nodes.is_empty()
    {
        eprintln!(
            "[extract timing] records={:.1}ms",
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
    Ok((assemble_list(paths, per, &root, options, paths)?, report))
}

/// [`extract`] for a caller that builds the graph itself (the extract
/// command): the assembled edges stay beside the extraction as compact
/// records ([`Assembled`]), which go to the build as they are instead of being
/// rebuilt as JSON first. A list that a JSON-only pass left as JSON is
/// converted here, on the run's workers, so the build holds no edge maps.
pub(crate) fn extract_assembled(paths: &[PathBuf], options: &ExtractOptions) -> Result<Assembled> {
    isolated(
        paths,
        options,
        extract_assembled_here,
        |assembled, failed| add_failed_sources(&mut assembled.extraction, failed),
    )
}

fn extract_assembled_here(paths: &[PathBuf], options: &ExtractOptions) -> Result<Assembled> {
    let root = resolved(
        options
            .root
            .as_deref()
            .or(options.cache_root.as_deref())
            .unwrap_or(&default_root(paths)),
    );
    if let Some(retry) = cpp_reconcile_inputs(paths, options, &root) {
        return extract_assembled_here(&retry.0, &retry.1);
    }
    let _sources = extractors::parse_cache::RunScope::begin();
    extractors::resolution_js::clear();
    extractors::markdown::clear_link_index_cache();
    let _scan = crate::fsutil::begin_scan(&root);
    let started = std::time::Instant::now();
    let (per, _) = records_list(paths, options, paths)?;
    if let Some(retry) = cpp_reconcile_additions(&per, paths, options, &root) {
        drop((per, _scan, _sources));
        return extract_assembled_here(&retry.0, &retry.1);
    }
    if std::env::var("GRAPHICLE_WATCH_TIMING").is_ok_and(|v| v == "1")
        && !options.resolution_context_nodes.is_empty()
    {
        eprintln!(
            "[extract timing] records={:.1}ms",
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
    let mut assembled = assemble_records(paths, per, &root, options, paths)?;
    // Lossless, and a list holding an edge that is no object stays JSON.
    let _ = assembled.edges.records();
    Ok(assembled)
}

/// A persisted C++ fold group that `paths` touch is extracted whole, and its
/// files leave the resolution context (Graphify 0.9.106, dd8a3148).
fn cpp_reconcile_inputs(
    paths: &[PathBuf],
    options: &ExtractOptions,
    root: &Path,
) -> Option<(Vec<PathBuf>, ExtractOptions)> {
    let (paths, nodes, edges) = crate::cpp_reconcile::reconcile_inputs(
        paths,
        &options.resolution_context_nodes,
        &options.resolution_context_edges,
        root,
    )?;
    Some((
        paths,
        ExtractOptions {
            resolution_context_nodes: nodes,
            resolution_context_edges: edges,
            ..options.clone()
        },
    ))
}

/// The unchanged files a fresh C++ declaration could fold with, added to the
/// run (Graphify 0.9.106, dd8a3148, c7141279).
fn cpp_reconcile_additions(
    per: &PerList,
    paths: &[PathBuf],
    options: &ExtractOptions,
    root: &Path,
) -> Option<(Vec<PathBuf>, ExtractOptions)> {
    let (paths, nodes, edges) = per_dispatch!(per, p => crate::cpp_reconcile::reconcile_additions(
        &p[..],
        paths,
        &options.resolution_context_nodes,
        &options.resolution_context_edges,
        root,
    ))?;
    Some((
        paths,
        ExtractOptions {
            resolution_context_nodes: nodes,
            resolution_context_edges: edges,
            ..options.clone()
        },
    ))
}

/// Parse/cache the immutable per-file inputs without performing cross-file resolution.
/// The caller owns the parse-cache run and serializes extractor-global state.
pub(crate) fn records_with_report(
    paths: &[PathBuf],
    options: &ExtractOptions,
    corpus_paths: &[PathBuf],
) -> Result<(Vec<Value>, ExtractReport)> {
    let (per, report) = records_in(paths, options, corpus_paths, false)?;
    Ok((per.into_values(), report))
}

/// [`records_with_report`] with every result in compact form where it
/// converts ([`FileRecords`]). A parsed file converts on the worker that
/// extracted it, after its AST cache entry was written from the extractor's
/// own JSON, so the cached bytes are unchanged; cache hits convert after
/// loading, on the run's workers.
fn records_list(
    paths: &[PathBuf],
    options: &ExtractOptions,
    corpus_paths: &[PathBuf],
) -> Result<(PerList, ExtractReport)> {
    records_in(
        paths,
        options,
        corpus_paths,
        !resolver_registry::json_only(),
    )
}

/// One file's result as a worker hands it back.
enum Parsed {
    Json(Value),
    Records(FileRecords),
}

fn records_in(
    paths: &[PathBuf],
    options: &ExtractOptions,
    corpus_paths: &[PathBuf],
    compact: bool,
) -> Result<(PerList, ExtractReport)> {
    let root = resolved(
        options
            .root
            .as_deref()
            .or(options.cache_root.as_deref())
            .unwrap_or(&default_root(paths)),
    );
    // A root the caller named bounds what the readers look at beyond a file
    // (the Shopify theme root): each file's extraction, on whichever thread
    // runs it, knows it ([`crate::fsutil::name_root`]).
    let named = options
        .root
        .is_some()
        .then(|| crate::fsutil::NamedPaths::of(&root));
    // Project-level extension -> language declarations (#2961), active for
    // this run (and handed to its workers below).
    let overrides = crate::rcfile::activate_language_overrides(&root);
    if !overrides.is_empty() {
        log::info!(
            "language overrides ({}): {}",
            crate::rcfile::RC_FILENAME,
            overrides
                .iter()
                .map(|(ext, target)| format!("{ext} -> {target}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    let cache_root = resolved(options.cache_root.as_deref().unwrap_or(Path::new(".")));
    let co = CacheOptions {
        root: root.clone(),
        cache_root: Some(cache_root),
        ..CacheOptions::default()
    };
    let mut cache = ExtractionCache::default();
    let mut per = vec![Value::Null; paths.len()];
    // The results that converted to compact form on their worker.
    let mut compacted: Vec<Option<FileRecords>> = if compact {
        std::iter::repeat_with(|| None).take(paths.len()).collect()
    } else {
        Vec::new()
    };
    let mut work = vec![];
    let mut report = ExtractReport::default();
    let worker_count = |items: usize| {
        if options.parallel {
            crate::par::workers(options.max_workers).min(items.max(1))
        } else {
            1
        }
    };
    let bypass = |path: &Path| {
        extractors::models::JS_CACHE_BYPASS_SUFFIXES.contains(&effective_suffix(path).as_str())
    };
    // Cache entries are located and read back in parallel (hashing every
    // source is most of a warm run); the stat index and counters are updated
    // in path order afterwards, as a sequential loop would.
    let refresh_paths = options
        .refresh_paths
        .iter()
        .map(|p| crate::detect_ignore::absolute_lexical(p))
        .collect::<FxHashSet<_>>();
    let mut candidates = vec![];
    for (i, path) in paths.iter().enumerate() {
        if get_extractor(path).is_none() {
            per[i] = json!({"nodes":[],"edges":[]});
            report.unsupported += 1;
            continue;
        }
        let refresh = (options.refresh_astro_cache && effective_suffix(path) == ".astro")
            || (!refresh_paths.is_empty()
                && refresh_paths.contains(&crate::detect_ignore::absolute_lexical(path)));
        if options.use_cache && !bypass(path) && !refresh {
            candidates.push(i);
        } else {
            work.push((i, path));
        }
    }
    // A Python file's syntax facts are kept beside its cached record, so a
    // cache hit is not parsed again by the cross-file passes either.
    let syntax_dir = options.use_cache.then(|| cache.syntax_dir(&co)).flatten();
    if !candidates.is_empty() {
        let _profiled = crate::profile::span("extract.records.cache_load");
        let candidate_paths = candidates
            .iter()
            .map(|i| paths[*i].as_path())
            .collect::<Vec<_>>();
        // Compact results: a hit converts on the worker that read it, so the
        // corpus never sits in memory as JSON (a warm run). The converted
        // record waits in its candidate's slot; the loader hands back a
        // placeholder. A path listed twice keeps the conversion for later.
        let position = candidate_paths
            .iter()
            .enumerate()
            .map(|(k, path)| (*path, k))
            .collect::<FxHashMap<_, _>>();
        let early = (compact && position.len() == candidate_paths.len()).then(|| {
            std::iter::repeat_with(OnceLock::<FileRecords>::new)
                .take(candidate_paths.len())
                .collect::<Vec<_>>()
        });
        // A file the project remaps to another language keys its entry with
        // the declaration (`cache_salt`), so the same bytes cached under the
        // old extractor are a miss.
        // Taken before the loader reads the files whose bytes key the entries.
        let generation = extractors::parse_cache::generation();
        let loaded = cache.load_many_salted(
            &candidate_paths,
            &co,
            worker_count(candidates.len()),
            |path: &Path| crate::rcfile::cache_salt(path),
            |path, entry, value| {
                // A compact result tightens what stays JSON when it converts.
                if !compact {
                    tighten(value);
                }
                if let Some(dir) = &syntax_dir {
                    keep_cached_syntax(dir, path, entry, generation);
                }
                if let (Some(slots), Some(&k)) = (&early, position.get(path)) {
                    match FileRecords::from_value(std::mem::take(value)) {
                        Ok(records) => {
                            let _ = slots[k].set(records);
                        }
                        Err(original) => *value = original,
                    }
                }
            },
        );
        let mut early = early.map(|slots| slots.into_iter().map(OnceLock::into_inner));
        for (i, loaded) in candidates.into_iter().zip(loaded) {
            let converted = early.as_mut().and_then(|slots| slots.next().flatten());
            match loaded {
                Ok(Some(value)) => {
                    match converted {
                        Some(records) => compacted[i] = Some(records),
                        None => per[i] = value,
                    }
                    report.unchanged += 1;
                }
                Ok(None) => work.push((i, &paths[i])),
                Err(e) => {
                    log::warn!("AST cache load failed: {e}");
                    work.push((i, &paths[i]));
                }
            }
        }
        work.sort_by_key(|(i, _)| *i);
    }
    report.changed = work.iter().map(|(_, p)| (*p).clone()).collect();
    // Declared before any parse so the run never retains a corpus worth of
    // trees; the cross-file resolvers parse on demand across these workers.
    if options.parallel {
        extractors::parse_cache::set_workers(worker_count(usize::MAX));
    }
    // Whether a freshly extracted record is written back to the cache. The
    // encoding and the write run on the extracting worker, outside any lock
    // (the stat-index changes the hashes imply are applied afterwards, in
    // path order), which keeps memory flat and the workers busy.
    // An anomalous zero-node record is not cached (#1666), but an intentional
    // decline such as a virtual workspace root (`skipped`) is, so repeat runs
    // neither re-extract nor re-report it (0.9.73, #3910).
    let cacheable = |path: &Path, value: &Value| {
        options.use_cache
            && !bypass(path)
            && value.get("error").is_none()
            && (value["nodes"].as_array().is_some_and(|a| !a.is_empty())
                || crate::build::truthy(&value["skipped"]))
    };
    // The service's source-aware profile resolves workspace entries against
    // the detected corpus. An ignored local dist/ build must not steal an
    // import from a source entry. Incremental callers pass the whole corpus,
    // including unchanged providers outside the current parsing subset.
    let corpus = (options.receiver_resolution
        && paths.iter().any(|path| {
            [
                ".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs", ".vue", ".svelte",
            ]
            .contains(&languages::suffix(path).as_str())
        }))
    .then(|| extractors::resolution_js::source_corpus(corpus_paths));
    // Once locating has prepared the entry directory, workers save through a
    // shared view of the cache and hand back the stat-index changes; before
    // that (nothing was located), each save takes the cache exclusively.
    let shared_dir = cache.shared_ast_dir(&co);
    let memo = cache::HashMemo::shared(cache.granularity());
    let cache = std::sync::RwLock::new(cache);
    let deferred = Mutex::new(Vec::new());
    let extract_one = |index: usize, path: &Path| {
        let profiled = crate::profile::enabled().then(std::time::Instant::now);
        let _corpus = extractors::resolution_js::enter_source_corpus(corpus.clone());
        let _named = crate::fsutil::carry_named_root(named.clone());
        let mut value = extract_file(path, Some(&root));
        // The files the result names as resolved, for the early stop
        // (`inputs`): a cache hit checks them again (`ExtractionCache`).
        for edge in value["edges"].as_array().into_iter().flatten() {
            if let Some(target) = edge.get("target_file").and_then(Value::as_str)
                && !target.is_empty()
            {
                crate::inputs::resolved(&cache::target_file_path(target, &root));
            }
        }
        if !compact {
            tighten(&mut value);
        }
        if cacheable(path, &value) {
            let salted;
            let co = match crate::rcfile::cache_salt(path) {
                Some(salt) => {
                    salted = CacheOptions {
                        salt: Some(salt),
                        ..co.clone()
                    };
                    &salted
                }
                None => &co,
            };
            let syntax = syntax_dir.as_ref().and_then(|_| encode_kept_syntax(path));
            let saved = ExtractionCache::encode_entry(path, &value, co).and_then(|bytes| {
                let Some(dir) = &shared_dir else {
                    return cache
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .save_encoded(path, &bytes, co, syntax.as_deref());
                };
                let (probe, written) = cache
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .save_encoded_shared(
                        path,
                        &bytes,
                        co,
                        dir,
                        &memo,
                        syntax_dir.as_deref().zip(syntax.as_deref()),
                    );
                if let Some(probe) = probe {
                    deferred
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push((index, probe));
                }
                written
            });
            if let Err(e) = saved {
                log::warn!("AST cache save failed: {e}");
            }
        }
        if let Some(started) = profiled {
            crate::profile::file_done(path, started.elapsed());
        }
        if !compact {
            return Parsed::Json(value);
        }
        match FileRecords::from_value(value) {
            Ok(records) => Parsed::Records(records),
            Err(mut value) => {
                tighten(&mut value);
                Parsed::Json(value)
            }
        }
    };
    let workers = worker_count(work.len());
    let parse_span = crate::profile::span("extract.records.parse");
    if options.parallel && work.len() >= 20 && workers > 1 {
        let next = AtomicUsize::new(0);
        let results = Mutex::new(vec![]);
        // Workers see this run's language overrides (`_worker_init`).
        let overrides = crate::rcfile::snapshot();
        // A worker the system refuses leaves its share to the others; when
        // it refuses them all, the files are extracted on this thread if it
        // has the parse stack, else the run fails (`par::try_pool`): a
        // library caller's smaller stack does not extract them.
        crate::par::try_pool(workers, || {
            overrides.install();
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some((index, path)) = work.get(i) else {
                    break;
                };
                let value = extract_one(*index, path);
                results
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((*index, value));
            }
        })
        .map_err(crate::Error::from)?;
        for (i, parsed) in results.into_inner().unwrap_or_else(|e| e.into_inner()) {
            match parsed {
                Parsed::Json(value) => per[i] = value,
                Parsed::Records(records) => compacted[i] = Some(records),
            }
        }
    }
    // The files no worker extracted, in order, on a thread with the parse
    // stack (the caller's may be smaller: a main thread has 8 MiB, a spawned
    // one 2 MiB), as the workers run; when the system refuses that thread,
    // the run fails rather than extract them on a smaller stack.
    let left: Vec<(usize, &Path)> = work
        .iter()
        .filter(|(i, _)| per[*i].is_null() && compacted.get(*i).is_none_or(Option::is_none))
        .map(|(i, path)| (*i, path.as_path()))
        .collect();
    if !left.is_empty() {
        let done = crate::par::try_with_parse_stack(|| {
            left.iter()
                .map(|(i, path)| (*i, extract_one(*i, path)))
                .collect::<Vec<_>>()
        })
        .map_err(crate::Error::from)?;
        for (i, parsed) in done {
            match parsed {
                Parsed::Json(value) => per[i] = value,
                Parsed::Records(records) => compacted[i] = Some(records),
            }
        }
    }
    drop(parse_span);
    crate::profile::report_files("extract.records.files");
    let flush_span = crate::profile::span("extract.records.cache_flush");
    let mut cache = cache.into_inner().unwrap_or_else(|e| e.into_inner());
    let mut deferred = deferred.into_inner().unwrap_or_else(|e| e.into_inner());
    deferred.sort_by_key(|(i, _)| *i);
    for (_, probe) in deferred {
        let _ = cache.apply_hash(probe);
    }
    cache.flush();
    drop(flush_span);
    let mut per = if compact {
        compact_list(per, compacted)
    } else {
        PerList::Values(per)
    };
    if options.test_identities {
        for (path, record) in paths.iter().zip(per.values()) {
            extractors::test_identities::augment(path, record, &root);
        }
        if compact {
            per.records();
        }
    }
    Ok((per, report))
}

/// The results as one compact list: those still JSON (cache hits, files
/// without an extractor, results that did not convert) convert on the run's
/// workers. If one of them does not convert, the whole list stays JSON.
fn compact_list(mut per: Vec<Value>, compacted: Vec<Option<FileRecords>>) -> PerList {
    let pending = compacted
        .iter()
        .enumerate()
        .filter(|(_, c)| c.is_none())
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    let converted = per_file::convert(
        pending
            .iter()
            .map(|&i| std::mem::take(&mut per[i]))
            .collect(),
        FileRecords::from_value,
    );
    if converted.iter().all(std::result::Result::is_ok) {
        let mut slots = compacted;
        for (i, records) in pending.into_iter().zip(converted) {
            slots[i] = records.ok();
        }
        return PerList::Records(
            slots
                .into_iter()
                .map(|records| records.expect("every result converted"))
                .collect(),
        );
    }
    for (i, records) in pending.into_iter().zip(converted) {
        per[i] = match records {
            Ok(records) => records.into_value(),
            Err(mut value) => {
                tighten(&mut value);
                value
            }
        };
    }
    for (i, records) in compacted.into_iter().enumerate() {
        if let Some(records) = records {
            per[i] = records.into_value();
        }
    }
    PerList::Values(per)
}

/// Which kept syntax facts the AST cache stores beside a file's record.
#[derive(Clone, Copy)]
enum StoredSyntax {
    Python,
    Java,
    Php,
}
fn stored_syntax(path: &Path) -> Option<StoredSyntax> {
    match path.extension()?.to_str()? {
        "py" => Some(StoredSyntax::Python),
        "java" => Some(StoredSyntax::Java),
        "php" | "phtml" | "php3" | "php4" | "php5" | "php7" | "phps" => Some(StoredSyntax::Php),
        _ => None,
    }
}
/// The bytes the AST cache keeps for the syntax facts this run's extraction
/// of `path` recorded (they stay kept for the run's own passes).
fn encode_kept_syntax(path: &Path) -> Option<Vec<u8>> {
    use extractors::{parse_cache, resolution_facts as facts, resolution_types as types};
    fn reencode<T: Send + 'static>(
        kind: &'static str,
        path: &Path,
        encode: impl FnOnce(&T) -> Option<Vec<u8>>,
    ) -> Option<Vec<u8>> {
        // Taken before the facts, so they are kept again no newer than they were.
        let generation = parse_cache::generation();
        let kept = parse_cache::take_facts(kind, path)?;
        let (bytes, kept) = match kept.downcast::<T>() {
            Ok(syntax) => (encode(&syntax), syntax as parse_cache::Facts),
            Err(other) => (None, other),
        };
        parse_cache::keep_facts(kind, path, kept, generation);
        bytes
    }
    match stored_syntax(path)? {
        StoredSyntax::Python => reencode(facts::PYTHON_SYNTAX, path, |s: &facts::PythonSyntax| {
            s.encode(path)
        }),
        StoredSyntax::Java => reencode(types::JAVA_SYNTAX, path, types::JavaSyntax::encode),
        StoredSyntax::Php => reencode(types::PHP_SYNTAX, path, types::PhpSyntax::encode),
    }
}
/// Keep the syntax facts stored beside the cached record `entry` of `path`
/// for this run's cross-file passes, when there are any for it.
fn keep_cached_syntax(dir: &Path, path: &Path, entry: &Path, generation: u64) {
    use extractors::{parse_cache, resolution_facts as facts, resolution_types as types};
    let Some(kind) = stored_syntax(path) else {
        return;
    };
    let Some(hash) = entry.file_stem() else {
        return;
    };
    let mut stored = dir.join(hash);
    stored.set_extension("json");
    // Not through a link at the entry's name (a shipped output folder can
    // hold one; GHSA-g6c9-j4vm-mwq4).
    let mut bytes = Vec::new();
    let read = crate::fsutil::open_no_follow(&stored)
        .and_then(|mut file| std::io::Read::read_to_end(&mut file, &mut bytes));
    if read.is_err() {
        return;
    }
    let _ = match kind {
        StoredSyntax::Python => facts::PythonSyntax::decode(path, &bytes).map(|s| {
            parse_cache::keep_facts(facts::PYTHON_SYNTAX, path, Box::new(s), generation);
        }),
        StoredSyntax::Java => types::JavaSyntax::decode(&bytes).map(|s| {
            parse_cache::keep_facts(types::JAVA_SYNTAX, path, Box::new(s), generation);
        }),
        StoredSyntax::Php => types::PhpSyntax::decode(&bytes).map(|s| {
            parse_cache::keep_facts(types::PHP_SYNTAX, path, Box::new(s), generation);
        }),
    };
}

/// Graphify #3946: a code file that parses cleanly but yields nothing beyond
/// its own file node is often a plain data literal the extractor has nothing
/// to model; without this it enters the graph as a silent, zero-edge node.
/// Exactly one node, so the zero-node case stays with the failure report;
/// files with parse errors (warned above), extractor errors, intentional
/// skips, no extractor, or only whitespace are not reported.
/// The files that lost symbols to a syntax-error region, as the warning of
/// [`failed_sources`] names them: (index, path relative to the root, error
/// line, symbols kept beside the file node). The record is stamped on the
/// file node, so it survives into graph.json (Graphify 0.9.132, #6182).
fn partial_sources<P: PerFile>(
    per: &[P],
    paths: &[PathBuf],
    root: &Path,
) -> Vec<(usize, String, Value, usize)> {
    let mut out = vec![];
    for (i, (r, p)) in per.iter().zip(paths).enumerate() {
        let errors = r.at("parse_errors");
        if !crate::build::truthy(errors) {
            continue;
        }
        let count = r.node_count().unwrap_or(0);
        if count > 1 && !crate::build::truthy(&errors["multiline_error"]) {
            continue;
        }
        let rel = p
            .strip_prefix(root)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/");
        let line = [&errors["lossy_error_line"], &errors["first_error_line"]]
            .into_iter()
            .find(|v| crate::build::truthy(v))
            .cloned()
            .unwrap_or(Value::Null);
        out.push((i, rel, line, count.saturating_sub(1)));
    }
    out
}
/// Stamps `partial_extraction` on the file node of each partial source: the
/// node labelled with the file's name whose source file names it.
fn stamp_partial_sources(per: &mut PerList, partial: Vec<(usize, String, Value, usize)>) {
    for (i, rel, line, kept) in partial {
        let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
        per.edit_json(i, |r| {
            for n in r["nodes"].as_array_mut().into_iter().flatten() {
                if n["label"].as_str() != Some(name.as_str()) {
                    continue;
                }
                let sf = n["source_file"].as_str().unwrap_or("").replace('\\', "/");
                if sf == rel || sf.ends_with(&format!("/{rel}")) {
                    n["partial_extraction"] =
                        json!({"error_line": line.clone(), "symbols_extracted": kept});
                }
            }
        });
    }
}
fn warn_symbolless_files<P: PerFile>(per: &[P], paths: &[PathBuf], root: &Path) {
    let truthy = crate::build::truthy;
    let mut files = vec![];
    for (r, p) in per.iter().zip(paths) {
        if truthy(r.at("parse_errors")) || truthy(r.at("error")) || truthy(r.at("skipped")) {
            continue;
        }
        if get_extractor(p).is_none() || r.node_count().is_none_or(|n| n != 1) {
            continue;
        }
        // Through the shared reader: not a path on another machine, nor a
        // link to one swapped in since the scan (GHSA-g6c9-j4vm-mwq4).
        let size = match crate::fsutil::read_local(p) {
            Ok(bytes) => {
                let blank = bytes
                    .utf8_chunks()
                    .all(|chunk| chunk.valid().chars().all(crate::detect_types::py_space));
                if blank {
                    continue;
                }
                bytes.len()
            }
            Err(_) => 0,
        };
        // `root` is resolved (never `\\?\` on Windows); compare `p` the same way.
        let p = crate::fsutil::plain(p);
        let rel = p.strip_prefix(root).unwrap_or(&p);
        files.push((rel.to_string_lossy().replace('\\', "/"), size));
    }
    if files.is_empty() {
        return;
    }
    let total_mb = files.iter().map(|(_, size)| *size as f64).sum::<f64>() / (1024.0 * 1024.0);
    let shown = files
        .iter()
        .take(5)
        .map(|(rel, _)| rel.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let more = if files.len() > 5 {
        format!(" (+{} more)", files.len() - 5)
    } else {
        String::new()
    };
    log::warn!(
        "{} code file(s) yielded no symbols ({total_mb:.2} MB) — a data file, or source this extractor models no symbols for: {shown}{more}",
        files.len()
    );
}

pub fn assemble(
    paths: &[PathBuf],
    per: Vec<Value>,
    root: &Path,
    options: &ExtractOptions,
) -> Result<Value> {
    // A root from `canonicalize` (`\\?\C:\...` on Windows) is compared with
    // the resolved paths of the records, which carry no verbatim prefix.
    let root = crate::fsutil::plain_root(root);
    crate::par::try_with_parse_stack(|| assemble_with_corpus(paths, per, &root, options, paths))
        .map_err(crate::Error::from)?
}

pub(crate) fn assemble_with_corpus(
    paths: &[PathBuf],
    per: Vec<Value>,
    root: &Path,
    options: &ExtractOptions,
    corpus_paths: &[PathBuf],
) -> Result<Value> {
    assemble_list(paths, PerList::Values(per), root, options, corpus_paths)
}

/// The sources of a run that failed, in input order.
struct Failed {
    /// Every source that failed: an error, or zero nodes from a wired
    /// extractor.
    all: Vec<String>,
    /// Those whose failure their content decides ([`CONTENT_FAILURE`]), every
    /// time they are listed.
    content: Vec<String>,
}
/// The sources skipped because a syntax tree of theirs nests deeper than
/// [`extractors::base::MAX_TREE_DEPTH`] ([`extractors::base::TOO_DEEP_ERROR`]).
fn too_deep_sources<P: PerFile>(per: &[P], paths: &[PathBuf]) -> BTreeSet<PathBuf> {
    per.iter()
        .zip(paths)
        .filter(|(r, _)| r.at("error").as_str() == Some(extractors::base::TOO_DEEP_ERROR))
        .map(|(_, p)| p.clone())
        .collect()
}
/// The failed sources of a run (and a warning per file with syntax errors).
/// The sources that failed (an error, or zero nodes from a wired extractor)
/// and those the extractor declined by design (`skipped`, Graphify 0.9.94,
/// #2879): stamped, yet with zero nodes, which the manifest marks `ast_empty`
/// so an incremental build stops re-queuing them.
fn failed_sources<P: PerFile>(per: &[P], paths: &[PathBuf]) -> (Failed, Vec<String>) {
    let mut failed = vec![];
    let mut failed_seen = BTreeSet::new();
    let mut retryable = BTreeSet::new();
    let mut skipped = vec![];
    let mut skipped_seen = BTreeSet::new();
    for (r, p) in per.iter().zip(paths) {
        let empty = r.nodes().is_none_or(<[P::R]>::is_empty);
        if crate::build::truthy(r.at("error"))
            || (empty && !crate::build::truthy(r.at("skipped")) && get_extractor(p).is_some())
        {
            let sf = p.to_string_lossy().into_owned();
            if !crate::build::truthy(r.at(CONTENT_FAILURE)) {
                retryable.insert(sf.clone());
            }
            if failed_seen.insert(sf.clone()) {
                failed.push(sf);
            }
        } else if crate::build::truthy(r.at("skipped")) {
            let sf = p.to_string_lossy().into_owned();
            if skipped_seen.insert(sf.clone()) {
                skipped.push(sf);
            }
        }
        if let Some(errors) = r.key("parse_errors")
            && (r.node_count().is_none_or(|n| n <= 1) || errors["multiline_error"] == true)
        {
            // The error region's line, else the first error's (Graphify
            // 0.9.96, #4711).
            let line = errors["lossy_error_line"]
                .as_u64()
                .or_else(|| errors["first_error_line"].as_u64());
            let place = line.map_or_else(
                || "syntax error".to_string(),
                |l| format!("error region at line {l}"),
            );
            log::warn!(
                "{} has syntax errors ({place}); extracted symbols may be incomplete",
                p.display()
            );
        }
    }
    let content = failed
        .iter()
        .filter(|sf| !retryable.contains(*sf))
        .cloned()
        .collect();
    (
        Failed {
            all: failed,
            content,
        },
        skipped,
    )
}

/// Copy every per-file node into `nodes` and move (with the intermediate
/// output: copy) every per-file edge into `edges`.
fn collect_records<P: PerFile>(
    per: &mut [P],
    include_intermediate: bool,
    nodes: &mut Vec<Value>,
    edges: &mut Vec<Value>,
) {
    nodes.reserve_exact(per.iter().filter_map(PerFile::node_count).sum());
    edges.reserve_exact(
        per.iter()
            .map(|r| r.at("edges").as_array().map_or(0, Vec::len))
            .sum(),
    );
    for r in per {
        nodes.extend(r.nodes().into_iter().flatten().map(Rec::to_value));
        // After this point nothing reads a per-file record's edges except the
        // `intermediate` output, so the records are moved rather than copied
        // unless that output is requested.
        match r.key_mut("edges") {
            Some(Value::Array(es)) if !include_intermediate => {
                edges.extend(std::mem::take(es));
            }
            Some(Value::Array(es)) => edges.extend(es.iter().cloned()),
            _ => {}
        }
    }
}

/// Disambiguate colliding node ids. Raw call records are shared with the
/// per-file results in the reference model: they are moved out for the pass
/// and back again afterwards, and the per-file nodes follow the corpus nodes.
fn disambiguate<P: PerFile>(
    per: &mut [P],
    nodes: &mut [Value],
    edges: &mut [Value],
    root: &Path,
    context_nodes: &[Value],
    context_stub_ids: &[String],
) {
    let mut raw = Vec::with_capacity(
        per.iter()
            .map(|r| r.raw_calls().map_or(0, <[P::R]>::len))
            .sum(),
    );
    for r in per.iter_mut() {
        if let Some(rs) = r.raw_calls_mut() {
            raw.extend(rs.iter_mut().map(std::mem::take));
        }
    }
    let before = nodes
        .iter()
        .map(|n| (s(n, "id").to_string(), s(n, "source_file").to_string()))
        .collect::<Vec<_>>();
    resolution::disambiguate_colliding_node_ids(
        nodes,
        edges,
        &mut raw[..],
        root,
        context_nodes,
        context_stub_ids,
    );
    norm::sync_per_nodes(per, &before, nodes);
    drop(before);
    // Moved back rather than copied: `bind_raw_calls` below reads the records
    // through `per`, in this same order.
    let mut raw = raw.into_iter();
    for r in per.iter_mut() {
        if let Some(rs) = r.raw_calls_mut() {
            for rc in rs {
                *rc = raw.next().unwrap_or_default();
            }
        }
    }
}

/// The cross-file passes that read the per-file results of one language at a
/// time (PHP, Java, Go and Python types and imports, Bash sources, Kotlin
/// imports), with the passes between them.
#[allow(clippy::too_many_arguments)]
fn language_passes<P: PerFile>(
    per: &mut [P],
    paths: &[PathBuf],
    nodes: &mut Vec<Value>,
    edges: &mut Vec<Value>,
    root: &Path,
    options: &ExtractOptions,
    ambiguous: &extractors::resolution_facts::AmbiguousModules,
    python: &merge::PythonOrigins,
) -> Result<()> {
    // Cross-file passes read the records of one language at a time; lend them
    // out of `per` instead of copying every record of that language. Files
    // are selected by their effective suffix (a `.graphiclerc` declaration
    // counts, #2961): exactly for Java, Go and Python, case-folded for PHP and
    // .NET, as upstream compares them. A pass that reads JSON gets the
    // selected results as JSON (`json_slice`: borrowed when they are); the
    // Java and Go passes read them in place, in either form.
    let select = |per: &mut [P], wanted: &dyn Fn(&Path) -> bool| {
        let mut idx = vec![];
        let mut rs = vec![];
        let mut ps = vec![];
        for (i, (r, p)) in per.iter_mut().zip(paths).enumerate() {
            if wanted(p) {
                idx.push(i);
                rs.push(std::mem::take(r));
                ps.push(p.clone());
            }
        }
        (idx, rs, ps)
    };
    let exact = |ext: &'static str| move |p: &Path| effective_suffix(p) == ext;
    let php = |p: &Path| {
        [
            ".php", ".phtml", ".php3", ".php4", ".php5", ".php7", ".phps",
        ]
        .contains(&effective_suffix(p).to_lowercase().as_str())
            && !p.to_string_lossy().to_lowercase().ends_with(".blade.php")
    };
    let dotnet = |p: &Path| {
        [".cs", ".razor", ".cshtml"].contains(&effective_suffix(p).to_lowercase().as_str())
    };
    let restore = |per: &mut [P], idx: Vec<usize>, rs: Vec<P>| {
        for (i, r) in idx.into_iter().zip(rs) {
            per[i] = r;
        }
    };
    let profiled = crate::profile::span("assemble.php_java_go_types");
    let (idx, php_records, pp) = select(per, &php);
    if !pp.is_empty() {
        types::resolve_php_type_references(&P::json_slice(&php_records), &pp, nodes, edges);
    }
    restore(per, idx, php_records);
    let (idx, java, jp) = select(per, &exact(".java"));
    if !jp.is_empty() {
        types::resolve_java_type_references(&java[..], &jp, nodes, edges);
    }
    restore(per, idx, java);
    let (idx, go, gp) = select(per, &exact(".go"));
    if !gp.is_empty() {
        types::resolve_go_type_references(
            &go[..],
            &gp,
            nodes,
            edges,
            root,
            &options.resolution_context_nodes,
            &options.resolution_context_edges,
        );
    }
    restore(per, idx, go);
    drop(profiled);
    let profiled = crate::profile::span("assemble.python_imports");
    let (idx, py, pyp) = select(per, &exact(".py"));
    if !pyp.is_empty() {
        // The root as the paths spell it (it may be reached through a link).
        let walked = options.root.as_deref().or(options.cache_root.as_deref());
        let walked = walked
            .map(crate::detect_ignore::absolute_lexical)
            .filter(|walked| pyp.iter().any(|p| p.starts_with(walked)));
        let added = types::cross_file_python_imports(
            &P::json_slice(&py),
            &pyp,
            nodes,
            edges,
            ambiguous,
            &options.resolution_context_nodes,
            walked.as_deref().unwrap_or(root),
        );
        edges.extend(added);
    }
    restore(per, idx, py);
    drop(profiled);
    let profiled = crate::profile::span("assemble.rewire_unique_stubs");
    {
        // An incremental build re-extracts only the changed files, so the
        // rewire also takes the unchanged ones as candidates. #4439: a Rust
        // `use` reached its declaration only when a type annotation had left
        // a sourceless node under the same id; the rewire is lent one for each
        // imported name that has none. Neither is kept, so an unresolved
        // import dangles as before.
        // A fresh node wins on an id collision, except a sourceless stub:
        // a full build sees the unchanged file's definition next to it
        // (`_with_resolution_context`, Graphify 0.9.128, 5c5fbe0b).
        let fresh = defined_ids(nodes);
        // One stub per importing file, not per name (Graphify 0.9.112,
        // #5240): another file's stub resolves within that file's crate, so
        // it cannot answer for this one.
        let real = nodes
            .iter()
            .filter(|n| !s(n, "source_file").is_empty())
            .map(|n| s(n, "id"))
            .collect::<FxHashSet<_>>();
        let stubbed = nodes
            .iter()
            .filter(|n| s(n, "source_file").is_empty())
            .map(|n| (s(n, "id"), s(n, "origin_file")))
            .collect::<FxHashSet<_>>();
        let mut use_stubs: Vec<Value> = vec![];
        let mut use_stub_index: FxHashMap<(String, String), usize> = FxHashMap::default();
        for e in edges.iter() {
            let Some(name) = e.get("_rust_use_name").and_then(Value::as_str) else {
                continue;
            };
            let target = s(e, "target");
            if !extract_python::is_identifier(name)
                || real.contains(target)
                || stubbed.contains(&(target, s(e, "source_file")))
            {
                continue;
            }
            // `crate`: the `use` names this crate (Graphify 0.9.96, #4699).
            let stub = json!({
                "id": target,
                "label": name,
                "file_type": "code",
                "source_file": "",
                "origin_file": e.get("source_file").cloned().unwrap_or(Value::Null),
                "_rust_use_roots": ["crate"],
            });
            let key = (target.to_string(), s(e, "source_file").to_string());
            match use_stub_index.get(&key) {
                Some(&i) => use_stubs[i] = stub,
                None => {
                    use_stub_index.insert(key, use_stubs.len());
                    use_stubs.push(stub);
                }
            }
        }
        drop(real);
        drop(stubbed);
        let context = options
            .resolution_context_nodes
            .iter()
            .filter(|n| !fresh.contains(s(n, "id")))
            .collect::<Vec<_>>();
        drop(fresh);
        let lent = use_stubs.iter().chain(context).collect::<Vec<_>>();
        merge::rewire_unique_stubs_with(nodes, &lent, edges, Some(root), python);
        // The rewire's scoping markers (Graphify 0.9.96, #4699).
        for n in nodes.iter_mut() {
            if let Some(n) = n.as_object_mut() {
                n.shift_remove("_rust_use_roots");
            }
        }
    }
    drop(profiled);
    let profiled = crate::profile::span("assemble.java_csharp_bash_kotlin");
    if !jp.is_empty() {
        let (idx, java, _) = select(per, &exact(".java"));
        edges.extend(types::cross_file_java_imports(&java[..], &jp));
        restore(per, idx, java);
        // After the rewire, which binds a stub to an unchanged file's
        // annotation of that name in an update.
        types::drop_java_lang_annotation_stubs(nodes, edges);
    }
    if paths.iter().any(|p| dotnet(p)) {
        extractors::csharp::resolve_csharp_type_references(nodes, edges)?;
        extractors::csharp::resolve_cross_file_csharp_imports(nodes, edges);
        merge::drop_shadowed_csharp_partial_bases(nodes, edges);
    }
    let sh_idx = per
        .iter()
        .zip(paths)
        .enumerate()
        .filter(|(_, (r, p))| {
            [".sh", ".bash"].contains(&languages::suffix(p).as_str())
                // A workflow's Bash steps (Graphify 0.9.124, #5565).
                || r.key("bash_sources")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
                || r.nodes().into_iter().flatten().any(|n| {
                    n.rec_get("metadata")
                        .is_some_and(|m| m["language"] == "bash")
                })
        })
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    if !sh_idx.is_empty() {
        let sh = sh_idx
            .iter()
            .map(|i| std::mem::take(&mut per[*i]))
            .collect::<Vec<_>>();
        let sp = sh_idx.iter().map(|i| paths[*i].clone()).collect::<Vec<_>>();
        let added = crate::symbol_resolution::resolve_bash_source_edges_with(
            &P::json_slice(&sh),
            &sp,
            root,
            edges,
            &options.resolution_context_nodes,
            &options.resolution_context_edges,
        );
        restore(per, sh_idx, sh);
        edges.extend(added?);
    }
    // Java and Kotlin share one namespace (Graphify 0.9.100, #4874): before
    // the Kotlin-only resolver and before call evidence is built.
    members::jvm_references(
        &*per,
        paths,
        nodes,
        edges,
        &options.resolution_context_nodes,
        root,
    );
    {
        let mut resolution_nodes = nodes.iter().collect::<Vec<_>>();
        if !options.resolution_context_nodes.is_empty() {
            let fresh = defined_ids(nodes);
            resolution_nodes.extend(
                options
                    .resolution_context_nodes
                    .iter()
                    .filter(|n| !s(n, "id").is_empty() && !fresh.contains(s(n, "id"))),
            );
        }
        // Kotlin import targets read the unchanged corpus's declarations
        // too, as a full build does (Graphify 0.9.110, #5185).
        members::kotlin_imports(&*per, &resolution_nodes, edges);
        // Quoted C/C++/ObjC includes outside the including file's directory,
        // to their header file nodes (#4354): after the id remaps, before the
        // import-evidence index of the bare-name pass reads the edges.
        merge::resolve_c_include_edges(edges, &resolution_nodes, Some(root));
    }
    drop(profiled);
    Ok(())
}

/// `_apply_python_import_bindings` (Graphify 0.9.115, #5229): a direct
/// Python call of a name a module-level `from` import binds may only reach
/// that name in that module, so the bare-name pass cannot bind it to an
/// unrelated namesake (an alias's included). The call keeps its import as
/// `_python_import_binding` and the files the module names as
/// `_python_import_files` (none when the module is not in the corpus). A
/// function that imports the name itself shadows the binding, and a file
/// outside the scan root keeps the plain fallback. In memory only: the
/// results were cached before resolution, so warm and incremental runs
/// bind alike.
fn apply_python_import_bindings<P: PerFile>(
    per: &mut [P],
    paths: &[PathBuf],
    bindings: &[extractors::resolution_facts::PythonImportBindings],
    module_files: &extract_python::ModuleFiles,
    root: &Path,
) {
    let by_path = bindings
        .iter()
        .filter(|b| !b.imported.is_empty())
        .map(|b| (b.path.as_path(), b))
        .collect::<FxHashMap<_, _>>();
    if by_path.is_empty() {
        return;
    }
    let root = resolved(root);
    for (result, path) in per.iter_mut().zip(paths) {
        let Some(file) = by_path.get(path.as_path()) else {
            continue;
        };
        if !resolved(path).starts_with(&root) {
            continue;
        }
        let Some(calls) = result.raw_calls_mut() else {
            continue;
        };
        for call in calls.iter_mut() {
            let callee = call.rec_get("callee").and_then(Value::as_str).unwrap_or("");
            let Some((imported, module, target)) = file.imported.get(callee) else {
                continue;
            };
            if call
                .rec_get("source_file")
                .is_none_or(|v| !crate::build::truthy(v))
                || call
                    .rec_get("is_member_call")
                    .is_some_and(crate::build::truthy)
                || call.rec_get("indirect").is_some_and(crate::build::truthy)
            {
                continue;
            }
            if let Some(scopes) = file.local_scopes.get(callee) {
                let site = call
                    .rec_get("_python_call_site")
                    .and_then(Value::as_array)
                    .and_then(|s| s.first())
                    .and_then(Value::as_u64);
                // A nearer import shadows the module binding.
                if site.is_none_or(|at| {
                    scopes
                        .iter()
                        .any(|(start, end)| (*start as u64) <= at && at < *end as u64)
                }) {
                    continue;
                }
            }
            let files: Vec<Value> = match target {
                Some(target) => vec![json!(resolved(target).to_string_lossy())],
                None => module_files
                    .get(&extractors::base::make_id([module.as_str()]))
                    .into_iter()
                    .flatten()
                    .map(|f| json!(f))
                    .collect(),
            };
            call.rec_set(
                "_python_import_binding",
                json!([
                    imported,
                    module,
                    target.as_ref().map(|t| t.to_string_lossy().into_owned())
                ]),
            );
            call.rec_set("_python_import_files", Value::Array(files));
        }
    }
}

/// The TypeScript owned-callable scopes of the per-file results, by path,
/// each with the plain, direct raw calls of its file (Graphify 0.9.123,
/// #5593).
fn ts_callable_scopes<P: PerFile>(
    paths: &[PathBuf],
    per: &[P],
) -> FxHashMap<PathBuf, extractors::resolution_facts::TsCallableScope> {
    let mut scopes = FxHashMap::default();
    for (path, result) in paths.iter().zip(per) {
        if let Some(scope) = extractors::resolution_facts::TsCallableScope::from_result(
            result.key("_ts_owned_callable_bodies"),
            result.key("_ts_local_call_offsets"),
            result.key("_ts_import_alias_calls"),
            result.key("_ts_local_alias_calls"),
        ) {
            scopes.insert(path.clone(), scope);
        }
    }
    if scopes.is_empty() {
        return scopes;
    }
    let by_file: FxHashMap<String, PathBuf> = scopes
        .keys()
        .map(|p| (p.to_string_lossy().into_owned(), p.clone()))
        .collect();
    let flag = |c: &P::R, key: &str| c.rec_get(key).is_some_and(crate::build::truthy);
    let text = |c: &P::R, key: &str| -> String {
        c.rec_get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    for call in raw_calls_of(per) {
        let Some(path) = by_file.get(&text(call, "source_file")) else {
            continue;
        };
        if flag(call, "is_member_call") || flag(call, "indirect") {
            continue;
        }
        let location = text(call, "source_location");
        let Ok(line) = location.strip_prefix('L').unwrap_or(&location).parse() else {
            continue;
        };
        if let Some(scope) = scopes.get_mut(path) {
            scope
                .calls
                .push((text(call, "caller_nid"), text(call, "callee"), line));
        }
    }
    scopes
}

/// Every raw call record of the per-file results, in file order.
fn raw_calls_of<P: PerFile>(per: &[P]) -> Vec<&P::R> {
    per.iter()
        .flat_map(|r| r.raw_calls().into_iter().flatten())
        .collect()
}

/// `_stamp_python_fixture_paths` (Graphify 0.9.92, #4332): repo-relative
/// locations for the pytest-fixture arm of the Python member resolver. A
/// re-extracted file carries absolute paths while an unchanged file's context
/// node is repo-relative, and the arm walks directories, so it gets one form.
/// In memory only: the results were cached before resolution.
fn stamp_python_fixture_paths(per: &mut PerList, root: &Path) {
    let rel = |source: &str| -> String {
        let path = Path::new(source);
        if !path.is_absolute() {
            return crate::fsutil::rel_string(path);
        }
        match resolved(path).strip_prefix(root) {
            Ok(relative) => crate::fsutil::rel_string(relative),
            Err(_) => crate::fsutil::rel_string(path),
        }
    };
    let truthy = |value: Option<&Value>| value.is_some_and(crate::build::truthy);
    let indices: Vec<usize> = per_dispatch!(&*per, p => p
        .iter()
        .enumerate()
        .filter(|(_, r)| {
            r.raw_calls().into_iter().flatten().any(|rc| truthy(rc.rec_get("_python_fixture_param")))
                || r.nodes().into_iter().flatten().any(|n| truthy(n.rec_get("_py_fixture")))
        })
        .map(|(i, _)| i)
        .collect());
    for i in indices {
        per.edit_json(i, |result| {
            for call in result["raw_calls"].as_array_mut().into_iter().flatten() {
                if truthy(call.get("_python_fixture_param")) && truthy(call.get("source_file")) {
                    let source = crate::python_compat::string(&call["source_file"]);
                    call["_python_test_file"] = json!(rel(&source));
                }
            }
            let mut located = serde_json::Map::new();
            for node in result["nodes"].as_array().into_iter().flatten() {
                if truthy(node.get("_py_fixture")) && truthy(node.get("source_file")) {
                    let source = crate::python_compat::string(&node["source_file"]);
                    located.insert(
                        crate::python_compat::string(&node["id"]),
                        json!(rel(&source)),
                    );
                }
            }
            if !located.is_empty() {
                result["_python_fixture_files"] = Value::Object(located);
            }
        });
    }
}

/// [`bind_raw_calls`] over the edge list in record form when it converts.
fn bind_per_file<P: PerFile>(
    per: &[P],
    nodes: &[Value],
    edges: &mut EdgeList,
    root: &Path,
) -> Vec<(String, Value)> {
    let raw = raw_calls_of(per);
    match edges.records() {
        Some(records) => bind_raw_calls(&raw[..], nodes, records, &[], root),
        None => bind_raw_calls(&raw[..], nodes, edges.values(), &[], root),
    }
}

/// An assembled extraction whose edge list is held beside it, in the form
/// assembly left it: compact records unless a JSON-only pass turned the list
/// back into JSON. The extract command hands both to the build as they are
/// ([`crate::build::build_owned_records`]), so the records are not rebuilt as
/// one JSON map each (Kubernetes: 1.4M edges, about 1.3 GB of maps beside the
/// records); [`Assembled::into_value`] gives the extraction everyone else reads.
pub(crate) struct Assembled {
    /// The extraction object, holding an empty `edges` array in its place.
    extraction: Value,
    edges: EdgeList,
}
impl Assembled {
    /// The extraction with its edges in place as JSON objects, converted on
    /// this thread: at the end of assembly the pages of the per-file records
    /// it just freed are this thread's, and the rebuilt maps reuse them.
    pub(crate) fn into_value(self) -> Value {
        let Self {
            mut extraction,
            edges,
        } = self;
        extraction["edges"] = Value::Array(edges.into_values());
        extraction
    }
    /// The extraction and the compact edge records that come before the edges
    /// it holds: the records with an empty `edges` array when the list is in
    /// record form, else no records and the JSON edges in place.
    pub(crate) fn into_parts(self) -> (Value, Vec<Attributes>) {
        match self.edges {
            EdgeList::Records(records) => (self.extraction, records),
            edges => (
                Self {
                    extraction: self.extraction,
                    edges,
                }
                .into_value(),
                Vec::new(),
            ),
        }
    }
}

/// [`assemble_records`] with the edges in place as JSON.
fn assemble_list(
    paths: &[PathBuf],
    per: PerList,
    root: &Path,
    options: &ExtractOptions,
    corpus_paths: &[PathBuf],
) -> Result<Value> {
    let _scan = crate::fsutil::begin_scan(root);
    assemble_records(paths, per, root, options, corpus_paths).map(Assembled::into_value)
}

/// Assembly over the per-file results in either form ([`PerList`]): the
/// passes read them through [`PerFile`], and a pass that reads only JSON gets
/// them converted for its run. The edges come back beside the extraction in
/// the form the passes left them ([`Assembled`]).
///
/// Assembly runs on the calling thread, and so do the resolution passes that
/// run sequentially ([`crate::extractors::parse_cache::par_map`]). They walk
/// syntax trees of files within the depth limit, so that thread has
/// [`crate::par::PARSE_STACK`]: every public entry ([`extract_with_report`],
/// [`assemble`], [`crate::incremental::extract`]) moves to one that has.
fn assemble_records(
    paths: &[PathBuf],
    mut per: PerList,
    root: &Path,
    options: &ExtractOptions,
    corpus_paths: &[PathBuf],
) -> Result<Assembled> {
    // Persisted C# method labels carry their owner (Graphify 0.9.98, #4883);
    // the resolvers match the bare `.Name()` form a fresh extraction makes.
    let bare_options;
    let options = match extractors::csharp::bare_csharp_method_labels_in_nodes(
        &options.resolution_context_nodes,
    ) {
        Some(nodes) => {
            bare_options = ExtractOptions {
                resolution_context_nodes: nodes,
                ..options.clone()
            };
            &bare_options
        }
        None => options,
    };
    let assemble_started = std::time::Instant::now();
    let _assemble_span = crate::profile::span("extract.assemble");
    let collect_span = crate::profile::span("assemble.collect");
    // Binding raw calls and default cross-file resolvers consult package entries
    // too. Keep the same source boundary as the parser workers, including when
    // an incremental call resolves only a dependency closure.
    let corpus = (options.receiver_resolution
        && corpus_paths.iter().any(|p| {
            [
                ".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs", ".vue", ".svelte",
            ]
            .contains(&languages::suffix(p).as_str())
        }))
    .then(|| extractors::resolution_js::source_corpus(corpus_paths));
    let _corpus = extractors::resolution_js::enter_source_corpus(corpus);
    let (failed, skipped) = per_dispatch!(&per, p => failed_sources(&p[..], paths));
    // The files skipped for nesting past the depth limit: the precise
    // Python and JavaScript passes leave them out too, as the main pass did.
    let too_deep = per_dispatch!(&per, p => too_deep_sources(&p[..], paths));
    per_dispatch!(&per, p => warn_symbolless_files(&p[..], paths, root));
    // A failed producer's partial payload must not overwrite the saved
    // definitions when the successful files are merged (Graphify 0.9.109,
    // #5189): only its error is kept.
    let failed_set = failed.all.iter().cloned().collect::<BTreeSet<_>>();
    for (i, p) in paths.iter().enumerate() {
        if failed_set.contains(p.to_string_lossy().as_ref()) {
            per.edit_json(i, |r| {
                if crate::build::truthy(&r["error"]) {
                    let mut kept = json!({"nodes": [], "edges": [], "error": r["error"].clone()});
                    if !r[CONTENT_FAILURE].is_null() {
                        kept[CONTENT_FAILURE] = r[CONTENT_FAILURE].clone();
                    }
                    *r = kept;
                }
            });
        }
    }
    let partial = per_dispatch!(&per, p => partial_sources(&p[..], paths, root));
    stamp_partial_sources(&mut per, partial);
    for (i, p) in paths.iter().enumerate() {
        if [".tf", ".tfvars", ".hcl"].contains(&languages::suffix(p).as_str()) {
            per.edit_json(i, |r| extractors::terraform::prepare_terraform(r, p, root))?;
        }
    }
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    per_dispatch!(&mut per, p => collect_records(
        &mut p[..],
        options.include_intermediate,
        &mut nodes,
        &mut edges,
    ));
    // #3729: absolute module names that more than one scanned file answers to
    // stay unresolved. The corpus, not an incremental subset, decides.
    let phase = |name: &str, since: std::time::Instant| {
        if !options.resolution_context_nodes.is_empty()
            && std::env::var("GRAPHICLE_WATCH_TIMING").is_ok_and(|v| v == "1")
        {
            eprintln!(
                "[extract timing] {name}={:.1}ms",
                since.elapsed().as_secs_f64() * 1000.0
            );
        }
    };
    let t = std::time::Instant::now();
    drop(collect_span);
    let profiled = crate::profile::span("assemble.python_modules");
    let (module_files, root_modules) = extract_python::absolute_import_alias_files(
        &extract_python::scan_paths(corpus_paths, &options.resolution_context_nodes, root),
        root,
    );
    let ambiguous = extract_python::ambiguous_modules(&module_files, &root_modules);
    per_dispatch!(&mut per, p => extract_python::suppress_ambiguous_imports(
        &mut edges,
        &nodes,
        &mut p[..],
        &ambiguous,
        &module_files,
        root,
    ));
    drop(profiled);
    phase("python_modules", t);
    let t = std::time::Instant::now();
    let profiled = crate::profile::span("assemble.symbol_resolution");
    // The unresolved JS/TS member calls, for calls through a default-exported
    // object (Graphify 0.9.102, #4963).
    let js_member_calls =
        per_dispatch!(&per, p => resolution::JsMemberCall::collect(raw_calls_of(&p[..])));
    let ts_scopes = per_dispatch!(&per, p => ts_callable_scopes(paths, &p[..]));
    let python_bindings = resolution::augment_symbol_resolution_edges(
        paths,
        &mut nodes,
        &mut edges,
        root,
        &ambiguous,
        &options.resolution_context_nodes,
        &js_member_calls,
        &ts_scopes,
    );
    drop(js_member_calls);
    drop(ts_scopes);
    per_dispatch!(&mut per, p => apply_python_import_bindings(
        &mut p[..],
        paths,
        &python_bindings,
        &module_files,
        root,
    ));
    let python_origins = merge::PythonOrigins {
        unresolved: python_bindings
            .into_iter()
            .filter(|b| !b.unresolved.is_empty())
            .map(|b| (resolved(&b.path), b.unresolved))
            .collect(),
        module_files,
    };
    drop(profiled);
    phase("symbol_resolution", t);
    let profiled = crate::profile::span("assemble.merge_decl_def");
    types::merge_decl_def_classes(&mut nodes, &mut edges);
    // The same fold for a Go package's type, which every file declaring a
    // method on it mints again under one id (#3399).
    types::merge_go_package_types(&mut nodes, &mut edges);
    if !options.resolution_context_nodes.is_empty() {
        // Graphify 0.9.128 (5c5fbe0b): a re-extracted copy of a Go type
        // declared in an unchanged file yields to that declaration.
        types::fold_go_types_into_context(
            &mut nodes,
            &mut edges,
            root,
            &options.resolution_context_nodes,
            &options.resolution_context_edges,
        );
    }
    drop(profiled);
    let profiled = crate::profile::span("assemble.normalize_ids");
    // The Markdown sidecars of Office documents sit in the output folder:
    // their ids must not depend on where that folder is.
    let converted = Some(resolved(&norm::converted_dir(
        root,
        options.cache_root.as_deref(),
    )))
    // Not a folder through a link to another machine (a shipped output
    // folder), which `resolved` leaves as it is spelled.
    .filter(|dir| crate::fsutil::may_follow(dir) && dir.is_dir());
    let converted = converted.as_deref();
    norm::stylesheet_import_targets(&nodes, &options.resolution_context_nodes, &mut edges, root);
    per_dispatch!(&mut per, p => norm::normalize_ids(paths, &mut nodes, &mut edges, &mut p[..], root, converted));
    drop(profiled);
    let profiled = crate::profile::span("assemble.repoint_python_imports");
    merge::repoint_python_imports(paths, &nodes, &mut edges, root);
    per_dispatch!(&mut per, p => merge::repoint_python_sys_path_imports(&p[..], &nodes, &mut edges, root));
    drop(profiled);
    let profiled = crate::profile::span("assemble.swift_csharp_merge");
    per_dispatch!(&mut per, p => merge::merge_swift_extensions(&p[..], &mut nodes, &mut edges));
    drop(profiled);
    let profiled = crate::profile::span("assemble.disambiguate");
    per_dispatch!(&mut per, p => {
        disambiguate(
            &mut p[..],
            &mut nodes,
            &mut edges,
            root,
            &options.resolution_context_nodes,
            &options.resolution_context_stub_ids,
        );
        // The C# partial merge runs after the colliding ids are salted apart
        // (0.9.91, #4411, #4428): it rewires every half's edges onto the
        // canonical half, and a canonical id that collides with another file's
        // node (`Spec.cs` next to `_Spec.cs`) would otherwise be split by its
        // edges' own source files, leaving them on a dead id. The halves are
        // joined by type path, whatever their (salted) ids.
        merge::merge_csharp_partials_of(&mut p[..], &mut nodes, &mut edges, paths, root);
    });
    merge::canonicalize_namespaces(&mut nodes, &mut edges);
    drop(profiled);
    per_dispatch!(&mut per, p => language_passes(&mut p[..], paths, &mut nodes, &mut edges, root, options, &ambiguous, &python_origins))?;
    // From here on the edges are compact records (eight bytes per field,
    // values shared through the value table) instead of one serde map each:
    // the call edges bound below and the ~10^5-10^6 repointed Go imports are
    // cloned and added in that form. Passes that read only JSON get it back
    // losslessly for their run (`EdgeList`).
    // Include-proven C++ forward declarations and zero-argument member
    // definitions fold into their definition and declaration (Graphify
    // 0.9.106, dd8a3148, c7141279).
    let forward = crate::cpp_reconcile::merge_cpp_forward_classes(
        &mut nodes,
        &mut edges,
        &options.resolution_context_nodes,
        &options.resolution_context_edges,
        root,
    );
    let member = crate::cpp_reconcile::merge_cpp_member_declarations(
        &mut nodes,
        &mut edges,
        &options.resolution_context_nodes,
        &options.resolution_context_edges,
        root,
    );
    if !forward.is_empty() || !member.remap.is_empty() {
        per_dispatch!(&mut per, p => {
            for record in p.iter_mut() {
                for call in record.raw_calls_mut().into_iter().flatten() {
                    let caller = call.rec_get("caller_nid").and_then(Value::as_str);
                    if let Some(to) = caller.and_then(|c| forward.get(c)).cloned() {
                        call.rec_set_str("caller_nid", &to);
                    }
                    member.apply(call);
                }
            }
        });
    }
    // Qualified C++ definitions owned by a class their file includes
    // (Graphify 0.9.101): before the bare-name and member passes.
    per_dispatch!(&mut per, p => members::cpp_out_of_line_methods(
        &mut p[..],
        &nodes,
        &mut edges,
        &options.resolution_context_nodes,
        &options.resolution_context_edges,
    ));
    let mut edges = EdgeList::Values(edges);
    stamp_python_fixture_paths(&mut per, root);
    if options.resolution_context_nodes.is_empty() && options.resolution_context_edges.is_empty() {
        let profiled = crate::profile::span("assemble.bind_raw_calls");
        let unlinked = per_dispatch!(&per, p => bind_per_file(&p[..], &nodes, &mut edges, root));
        crate::rust_unlinked::keep(&mut nodes, unlinked);
        drop(profiled);
        let _profiled = crate::profile::span("assemble.run_defaults");
        run_defaults(paths, &mut per, &mut nodes, &mut edges);
    } else {
        let edges = edges.values();
        let _profiled = crate::profile::span("assemble.context_resolve");
        // GRAPHICLE_WATCH_TIMING=1: where a live update's extract time goes.
        let timing = std::env::var("GRAPHICLE_WATCH_TIMING").is_ok_and(|v| v == "1");
        if timing {
            eprintln!(
                "[extract timing] cross_file={:.1}ms",
                assemble_started.elapsed().as_secs_f64() * 1000.0
            );
        }
        let mut last = std::time::Instant::now();
        let mut mark = |phase: &str| {
            if timing {
                eprintln!(
                    "[extract timing] {phase}={:.1}ms",
                    last.elapsed().as_secs_f64() * 1000.0
                );
                last = std::time::Instant::now();
            }
        };
        let _crates = crate::symbol_resolution::crate_base(root);
        // A fresh sourceless stub does not hide an unchanged file's
        // definition of its id (Graphify 0.9.128, 5c5fbe0b).
        let ids = defined_ids(&nodes);
        let mut resolution_nodes = nodes.clone();
        resolution_nodes.extend(
            options
                .resolution_context_nodes
                .iter()
                .filter(|n| !s(n, "id").is_empty() && !ids.contains(s(n, "id")))
                .cloned(),
        );
        drop(ids);
        mark("context_nodes");
        let unlinked = per_dispatch!(&per, p => bind_raw_calls(
            &raw_calls_of(&p[..])[..],
            &resolution_nodes,
            edges,
            &options.resolution_context_edges,
            root,
        ));
        crate::rust_unlinked::keep(&mut resolution_nodes, unlinked);
        mark("bind_raw_calls");
        let mut combined = edges.clone();
        combined.extend(options.resolution_context_edges.iter().cloned());
        let (n0, e0) = (resolution_nodes.len(), combined.len());
        mark("context_edges");
        // A changed `_test.go` declaring a method on an unchanged file's Go
        // struct mints its own node for it, which shadows the declaration;
        // the field names (which hide promoted methods) live only on the
        // declaration, so they are lent for the resolvers and taken back
        // after (Graphify 0.9.130, #6031).
        let context_field_names: FxHashMap<&str, &Value> = options
            .resolution_context_nodes
            .iter()
            .filter(|n| !s(n, "id").is_empty() && n["_go_field_names"].is_array())
            .map(|n| (s(n, "id"), &n["_go_field_names"]))
            .collect();
        // Each borrowing node is marked, so the names are taken back from
        // it alone, never from a declaration of the same id that has its own.
        let mut lent = false;
        if !context_field_names.is_empty() {
            for n in resolution_nodes.iter_mut() {
                if let Some(names) = context_field_names.get(s(n, "id"))
                    && !crate::build::truthy(&n["_go_field_names"])
                    && n.is_object()
                {
                    lent = true;
                    n["_go_field_names"] = (*names).clone();
                    n["_go_field_names_lent"] = Value::Bool(true);
                }
            }
        }
        drop(context_field_names);
        let mut combined = EdgeList::Values(combined);
        run_defaults(paths, &mut per, &mut resolution_nodes, &mut combined);
        let combined = combined.into_values();
        if lent {
            for n in resolution_nodes.iter_mut() {
                if let Some(map) = n.as_object_mut()
                    && map.shift_remove("_go_field_names_lent").is_some()
                {
                    map.shift_remove("_go_field_names");
                }
            }
        }
        mark("resolvers");
        // The scratch list starts with the fresh nodes in their order, so each
        // takes back its own copy: two nodes may share an id (`data.go` and
        // the `Data` it declares in the package `render`).
        for (n, new) in nodes.iter_mut().zip(&resolution_nodes) {
            *n = new.clone();
        }
        for (i, e) in edges.iter_mut().enumerate() {
            *e = combined[i].clone();
        }
        nodes.extend(resolution_nodes[n0..].iter().cloned());
        edges.extend(combined[e0..].iter().cloned());
        mark("copy_back");
    }
    // Past the resolvers, only receiver resolution and the intermediate output
    // read the per-file records. Without those, free the records here rather
    // than after `finish`: their raw calls and node copies (Kubernetes: about
    // 1.5 GB as JSON) would otherwise sit beside every new call and import
    // edge until assembly ends. Freed on this thread so the passes below reuse
    // the pages.
    let mut per = if options.receiver_resolution || options.include_intermediate {
        Some(per)
    } else {
        let _profiled = crate::profile::span("assemble.release_records");
        drop(per);
        None
    };
    // A Rust `use` group keeps one edge per binding; the group edge only
    // served the passes above (#4135).
    // A `use crate::m::f;` edge still on its bare item placeholder keeps
    // `_rust_use_module_path`: a later incremental run that adds m's file
    // needs it to widen to this importer (Graphify 0.9.127, #5725). The
    // resolved ids include the context nodes: on an incremental run `nodes`
    // holds only the changed files.
    let resolved_ids = nodes
        .iter()
        .chain(options.resolution_context_nodes.iter())
        .filter(|n| n.get("source_file").is_some_and(crate::build::truthy))
        .filter_map(|n| n.get("id").and_then(Value::as_str))
        .map(str::to_owned)
        .collect::<FxHashSet<_>>();
    match &mut edges {
        EdgeList::Values(values) => drop_rust_use_groups(values, &resolved_ids),
        EdgeList::Records(records) => drop_rust_use_groups(records, &resolved_ids),
    }
    let profiled = crate::profile::span("assemble.receiver_precise_routes");
    let unresolved_calls = if options.receiver_resolution {
        let per: &[Value] = match per.as_mut() {
            Some(per) => per.values(),
            None => &[],
        };
        Some(extractors::receiver_resolution::resolve(
            paths,
            per,
            &nodes,
            edges.values(),
            root,
        ))
    } else {
        None
    };
    if options.precise {
        let precise_paths;
        let walked_paths = if too_deep.is_empty() {
            paths
        } else {
            precise_paths = paths
                .iter()
                .filter(|p| !too_deep.contains(*p))
                .cloned()
                .collect::<Vec<_>>();
            &precise_paths[..]
        };
        extractors::precise_python::resolve(
            walked_paths,
            &nodes,
            edges.values(),
            &options.resolution_context_nodes,
            &options.resolution_context_edges,
            root,
        );
        extractors::precise_dart::resolve(
            &mut nodes,
            edges.values(),
            &options.resolution_context_nodes,
            root,
        );
        #[cfg(feature = "precise-js")]
        extractors::precise_js::resolve(
            walked_paths,
            &nodes,
            edges.values(),
            &options.resolution_context_nodes,
            &options.resolution_context_edges,
            root,
        );
        let indexer = extractors::precise_scip::resolve(
            paths,
            &nodes,
            edges.values(),
            &options.resolution_context_nodes,
            &options.resolution_context_edges,
            root,
        );
        // How strongly each call edge is supported (`evidence`), raised by
        // SCIP indexes and, with GRAPHICLE_TRACE, by runtime traces.
        let traces = extractors::evidence::trace_paths();
        let runtime = if traces.is_empty() {
            Default::default()
        } else {
            let all = nodes
                .iter()
                .chain(&options.resolution_context_nodes)
                .collect::<Vec<_>>();
            extractors::evidence::runtime_pairs(&all, root, &traces)
        };
        extractors::evidence::annotate(edges.values(), &indexer, &runtime);
    }
    if extractors::routes::enabled() {
        extractors::routes::resolve(
            paths,
            &mut nodes,
            edges.values(),
            &options.resolution_context_nodes,
            root,
        );
    }
    drop(profiled);
    let profiled = crate::profile::span("assemble.finish");
    match &mut edges {
        EdgeList::Values(values) => norm::finish(&mut nodes, values, root, converted),
        EdgeList::Records(records) => norm::finish(&mut nodes, records, root, converted),
    }
    // Recovered C++ branch ranges reach the edges resolvers made (Graphify
    // 0.9.106, 81ade8f8).
    match &mut edges {
        EdgeList::Values(values) => {
            extractors::cpp_conditional::stamp_condition_provenance(&mut nodes, values)
        }
        EdgeList::Records(records) => {
            extractors::cpp_conditional::stamp_condition_provenance(&mut nodes, records)
        }
    }
    // A construction ends on the class's constructor (Graphify 0.9.137,
    // 1ecd1cd3): after every pass that makes or moves a call.
    let (context_nodes, context_edges) = (
        &options.resolution_context_nodes,
        &options.resolution_context_edges,
    );
    match &mut edges {
        EdgeList::Values(values) => {
            crate::construction_calls::redirect(&nodes, values, context_nodes, context_edges)
        }
        EdgeList::Records(records) => {
            crate::construction_calls::redirect(&nodes, records, context_nodes, context_edges)
        }
    }
    drop(profiled);
    // A sourceless stub can share its id with a definition in an unchanged
    // file (`v1.Node` and `Node` in `v1/types.go` are both `v1_node`). A
    // full build keeps the definition; a returned stub would replace it
    // when merged into the graph (Graphify 0.9.128, 5c5fbe0b).
    if !options.resolution_context_nodes.is_empty() {
        let defined = defined_ids(&options.resolution_context_nodes);
        nodes.retain(|n| !s(n, "source_file").is_empty() || !defined.contains(s(n, "id")));
    }
    let mut result = serde_json::Map::new();
    result.insert("nodes".into(), Value::Array(nodes));
    // The edges stay beside the result ([`Assembled`]); this keeps the key's
    // place.
    result.insert("edges".into(), Value::Array(Vec::new()));
    result.insert("input_tokens".into(), json!(0));
    result.insert("output_tokens".into(), json!(0));
    result.insert("failed_sources".into(), json!(failed.all));
    result.insert("content_failed_sources".into(), json!(failed.content));
    result.insert("skipped_sources".into(), json!(skipped));
    // Only a successful extraction (a deliberate decline included) may
    // replace a source's saved records (Graphify 0.9.109, #5189).
    let extracted = paths
        .iter()
        .filter(|p| !failed_set.contains(p.to_string_lossy().as_ref()))
        .collect::<Vec<_>>();
    result.insert("extracted_sources".into(), json!(extracted));
    let mut result = Value::Object(result);
    if let Some(mut unresolved) = unresolved_calls {
        for u in &mut unresolved {
            if let Some(sf) = u["source_file"].as_str() {
                u["source_file"] = json!(resolution::source_key(sf, root));
            }
        }
        result["unresolved_calls"] = json!(unresolved);
    }
    if options.include_intermediate {
        let per: &[Value] = match per.as_mut() {
            Some(per) => per.values(),
            None => &[],
        };
        result["intermediate"] = json!(per);
    }
    if let Some(per) = per {
        crate::par::drop_later(per);
    }
    Ok(Assembled {
        extraction: result,
        edges,
    })
}

/// `_jvm_scope_index` (Graphify 0.9.102, #4935): method -> declaring class,
/// class -> its `inherits` targets, nested class -> enclosing class, and the
/// sourceless ids (classes declared outside the corpus).
struct JvmScope<'a> {
    owner_of: FxHashMap<&'a str, &'a str>,
    bases_of: FxHashMap<&'a str, Vec<&'a str>>,
    enclosing_of: FxHashMap<&'a str, &'a str>,
    sourceless: FxHashSet<&'a str>,
}
impl<'a> JvmScope<'a> {
    fn new<E: Rec>(nodes: &'a [Value], edges: &'a [E]) -> Self {
        let mut scope = Self {
            owner_of: FxHashMap::default(),
            bases_of: FxHashMap::default(),
            enclosing_of: FxHashMap::default(),
            sourceless: nodes
                .iter()
                .filter(|n| !n.get("source_file").is_some_and(crate::build::truthy))
                .map(|n| s(n, "id"))
                .collect(),
        };
        for e in edges {
            let (source, target) = (rs(e, "source"), rs(e, "target"));
            match rs(e, "relation") {
                "method" => {
                    scope.owner_of.insert(target, source);
                }
                "inherits" => scope.bases_of.entry(source).or_default().push(target),
                "contains" => {
                    scope.enclosing_of.insert(target, source);
                }
                _ => {}
            }
        }
        scope
    }
    /// `_jvm_reachable_candidates`: when a class in the caller's chain (its
    /// own class, bases, enclosing classes) extends a class outside the
    /// corpus, a bare call may name that base's member: keep only candidates
    /// that are no class member, belong to the chain, or are imported by
    /// name. A chain fully in the corpus keeps every candidate.
    fn reachable(
        &self,
        candidates: Vec<String>,
        caller: &str,
        callee: &str,
        imported: impl Fn(&str) -> bool,
    ) -> Vec<String> {
        let mut chain: FxHashSet<&str> = FxHashSet::default();
        let mut todo = vec![self.owner_of.get(caller).copied().unwrap_or(caller)];
        let mut external = false;
        while let Some(class) = todo.pop() {
            if !chain.insert(class) {
                continue;
            }
            for &base in self.bases_of.get(class).into_iter().flatten() {
                if self.sourceless.contains(base) {
                    external = true;
                } else {
                    todo.push(base);
                }
            }
            if let Some(&outer) = self.enclosing_of.get(class) {
                todo.push(outer);
            }
        }
        if !external {
            return candidates;
        }
        let by_name = imported(&extractors::base::make_id([callee]));
        candidates
            .into_iter()
            .filter(|c| {
                self.owner_of
                    .get(c.as_str())
                    .is_none_or(|owner| chain.contains(owner))
                    || imported(c)
                    || by_name
            })
            .collect()
    }
}
/// Method -> declaring class and class -> its supertypes, for a Kotlin
/// function reference.
#[derive(Default)]
struct KotlinReferenceIndex {
    owner_of: FxHashMap<String, String>,
    supertypes: FxHashMap<String, Vec<String>>,
}
impl KotlinReferenceIndex {
    /// `_kotlin_reference_candidates` (Graphify 0.9.129, #5926): what a
    /// Kotlin `::name` in `caller` can mean: the method nearest up its
    /// class's supertypes, else a top-level function (the caller's file
    /// first) or a member the file imports. Another class's method is never
    /// in scope.
    fn candidates(
        &self,
        candidates: Vec<String>,
        caller: &str,
        callee: &str,
        imported: impl Fn(&str) -> bool,
        same_file: &FxHashSet<String>,
    ) -> Vec<String> {
        let mut seen: FxHashSet<&str> = FxHashSet::default();
        let mut level: Vec<&str> = self
            .owner_of
            .get(caller)
            .map(String::as_str)
            .into_iter()
            .collect();
        while !level.is_empty() {
            seen.extend(level.iter().copied());
            let hits: Vec<String> = candidates
                .iter()
                .filter(|c| {
                    self.owner_of
                        .get(c.as_str())
                        .is_some_and(|owner| level.contains(&owner.as_str()))
                })
                .cloned()
                .collect();
            if !hits.is_empty() {
                return if hits.len() == 1 { hits } else { vec![] };
            }
            let mut next: Vec<&str> = vec![];
            for class in &level {
                for base in self.supertypes.get(*class).into_iter().flatten() {
                    if !seen.contains(base.as_str()) && !next.contains(&base.as_str()) {
                        next.push(base);
                    }
                }
            }
            level = next;
        }
        let by_name = imported(&extractors::base::make_id([callee]));
        let in_scope: Vec<String> = candidates
            .into_iter()
            .filter(|c| !self.owner_of.contains_key(c.as_str()) || imported(c) || by_name)
            .collect();
        let local: Vec<String> = in_scope
            .iter()
            .filter(|c| same_file.contains(c.as_str()))
            .cloned()
            .collect();
        if local.is_empty() { in_scope } else { local }
    }
}
/// The ids of the nodes that carry a source file: a fresh one of these hides
/// the same id in the resolution context; a sourceless stub does not
/// (`_with_resolution_context`, Graphify 0.9.128, 5c5fbe0b).
fn defined_ids(nodes: &[Value]) -> FxHashSet<&str> {
    nodes
        .iter()
        .filter(|n| !s(n, "source_file").is_empty())
        .map(|n| s(n, "id"))
        .collect()
}
/// Drop the Rust `use` group edges and the binding markers (#4135).
fn drop_rust_use_groups<E: Rec>(edges: &mut Vec<E>, resolved_ids: &FxHashSet<String>) {
    edges.retain_mut(|e| {
        let group = e.rec_shift_remove("_rust_use_group");
        e.rec_shift_remove("_rust_use_binding");
        e.rec_shift_remove("_rust_use_name");
        e.rec_shift_remove("_rust_pub_use");
        if e.rec_get("target")
            .and_then(Value::as_str)
            .is_some_and(|t| resolved_ids.contains(t))
        {
            e.rec_shift_remove("_rust_use_module_path");
        }
        !group.is_some_and(|g| crate::build::truthy(&g))
    });
}
/// The nodes by id and the type of each C# method with an arity, built once
/// per binding pass when a C# call first meets several candidates.
type OverloadIndex<'a> = (FxHashMap<&'a str, &'a Value>, FxHashMap<String, String>);
/// `_csharp_collapse_overloads` (Graphify 0.9.95, #4584): the overloads of
/// one C# method among `candidates` fold into one. Overloads of a name on one
/// type are separate nodes, so a bare-name lookup saw rival definitions that,
/// all in one file, no tie-breaker could choose between: the argument count
/// picks the overload when exactly one fits, else the first declared one
/// stands for the name. `owner` maps a method with an arity to its type.
fn csharp_collapse_overloads(
    candidates: Vec<String>,
    argc: Option<i64>,
    owner: &FxHashMap<String, String>,
    node_by_id: &FxHashMap<&str, &Value>,
) -> Vec<String> {
    let mut groups: Vec<(Option<&str>, Vec<&str>)> = vec![];
    for c in &candidates {
        let key = owner.get(c.as_str()).map(String::as_str);
        match groups.iter_mut().find(|(k, members)| {
            (key.is_some() && *k == key)
                || (key.is_none() && k.is_none() && members[0] == c.as_str())
        }) {
            Some((_, members)) => members.push(c.as_str()),
            None => groups.push((key, vec![c.as_str()])),
        }
    }
    if groups.len() == candidates.len() {
        return candidates;
    }
    let null = Value::Null;
    let mut keep: FxHashSet<String> = FxHashSet::default();
    for (_, members) in &groups {
        if members.len() == 1 {
            keep.insert(members[0].to_string());
            continue;
        }
        let overloads = || {
            members
                .iter()
                .map(|m| (*m, node_by_id.get(m).map_or(&null, |n| &n["metadata"])))
        };
        // Else the first declared that fits the call (Graphify 0.9.130,
        // #5968).
        let picked = crate::extractors::engine_types::csharp_pick_overload(overloads(), argc)
            .or_else(|| crate::extractors::engine_types::first_fitting_overload(overloads(), argc));
        keep.insert(picked.unwrap_or(members[0]).to_string());
    }
    candidates
        .into_iter()
        .filter(|c| keep.contains(c))
        .collect()
}
/// Returns the Rust calls of a module's function by path that end on none
/// (#133), each with its caller, for [`crate::rust_unlinked::keep`].
pub fn bind_raw_calls<E: Rec, R: Rec>(
    raw: &[&R],
    nodes: &[Value],
    edges: &mut Vec<E>,
    context_edges: &[Value],
    root: &Path,
) -> Vec<(String, Value)> {
    let mut unlinked = vec![];
    // C# overload index (0.9.95, #4584), built on first use.
    let mut overload_index: Option<OverloadIndex<'_>> = None;
    // Every table here is lookup-only, so hashing replaces ordered maps.
    let mut labels: FxHashMap<&str, Vec<String>> = FxHashMap::default();
    let mut ci: FxHashMap<String, Vec<String>> = FxHashMap::default();
    let mut callable = FxHashSet::default();
    let mut classes = FxHashSet::default();
    let mut sf_file: FxHashMap<&str, String> = FxHashMap::default();
    // A Rust call onto a bare-name node (struct/enum) constructs a value.
    let mut id_label: FxHashMap<&str, &str> =
        FxHashMap::with_capacity_and_hasher(nodes.len(), Default::default());
    for n in nodes {
        if !s(n, "id").is_empty() {
            id_label.insert(s(n, "id"), s(n, "label"));
        }
        // A C# constructor is named like its type but never called by name
        // (Graphify 0.9.104, #5054); a TypeScript alias signature needs a
        // typed receiver (Graphify 0.9.121) and a factory-local callable is
        // reached only in its scope (Graphify 0.9.123, #5593).
        if s(n, "file_type") != "rationale"
            && s(n, "type") != "namespace"
            && !crate::extract_members::is_csharp_constructor_node(n)
            && !crate::extract_members::is_csharp_explicit_interface_node(n)
            && !resolution::is_member_only_kind(n)
        {
            let name = s(n, "label")
                .trim_matches(['(', ')'])
                .trim_start_matches('.');
            if !name.is_empty() {
                labels.entry(name).or_default().push(s(n, "id").into());
                if merge::case_insensitive(s(n, "source_file")) {
                    ci.entry(name.to_lowercase())
                        .or_default()
                        .push(s(n, "id").into());
                }
            }
        }
        if field(n, "_callable") == Some(&Value::Bool(true)) {
            callable.insert(s(n, "id"));
        }
        if field(n, "_callable_class") == Some(&Value::Bool(true)) {
            classes.insert(s(n, "id"));
        }
        let sf = s(n, "source_file");
        if !sf.is_empty()
            && Path::new(sf).file_name().and_then(|s| s.to_str()) == Some(s(n, "label"))
        {
            sf_file.entry(sf).or_insert(s(n, "id").to_string());
        }
    }
    let mut id_file: FxHashMap<&str, String> =
        FxHashMap::with_capacity_and_hasher(nodes.len(), Default::default());
    let mut id_source: FxHashMap<&str, &str> =
        FxHashMap::with_capacity_and_hasher(nodes.len(), Default::default());
    // A file's node id, derived once per source file rather than per node.
    let mut file_ids: FxHashMap<&str, String> = FxHashMap::default();
    for n in nodes {
        let sf = s(n, "source_file");
        if sf.is_empty() {
            continue;
        }
        id_source.insert(s(n, "id"), sf);
        let file = match sf_file.get(sf) {
            Some(file) => file.clone(),
            None => file_ids
                .entry(sf)
                .or_insert_with(|| {
                    let p = Path::new(sf);
                    merge::file_node_id(p.strip_prefix(root).unwrap_or(p))
                })
                .clone(),
        };
        id_file.insert(s(n, "id"), file);
    }
    let mut symbols: FxHashMap<&str, FxHashSet<&str>> = FxHashMap::default();
    let mut modules: FxHashMap<&str, FxHashSet<&str>> = FxHashMap::default();
    let mut pair_ids = PairIds::default();
    let mut existing: FxHashSet<(u32, u32)> =
        FxHashSet::with_capacity_and_hasher(edges.len(), Default::default());
    let mut call_pairs: FxHashSet<(u32, u32)> = FxHashSet::default();
    // The first call-like edge of each (pair, indirect), so a repeated call
    // of a resolved pair adds its site to that edge's `also_seen` (Graphify
    // 0.9.130, #5969): `Ok(i)` an edge given, `Err(j)` one added here.
    let mut call_edges: FxHashMap<((u32, u32), bool), std::result::Result<usize, usize>> =
        FxHashMap::default();
    // (edge, evidence) folds, applied once the tables stop borrowing `edges`.
    let mut repeat_sites = crate::build::RepeatSites::new();
    for (index, e) in edges.iter().enumerate() {
        let (source, target, relation) = (rs(e, "source"), rs(e, "target"), rs(e, "relation"));
        // A Rust `use` binding edge is not evidence that the caller's file
        // imported the callee's module (#4135).
        if let Some(map) = match relation {
            "imports" => Some(&mut symbols),
            "imports_from"
                if !e
                    .rec_get("_rust_use_binding")
                    .is_some_and(crate::build::truthy) =>
            {
                Some(&mut modules)
            }
            _ => None,
        } {
            map.entry(source).or_default().insert(target);
        }
        let pair = pair_ids.pair(source, target);
        existing.insert(pair);
        if ["calls", "indirect_call"].contains(&relation) {
            call_pairs.insert(pair);
            call_edges
                .entry((pair, relation == "indirect_call"))
                .or_insert(Ok(index));
        }
    }
    let repeat_site = |rc: &R, confidence: &str, score: f64| {
        let mut ev = serde_json::Map::new();
        ev.insert("confidence".into(), json!(confidence));
        ev.insert("confidence_score".into(), json!(score));
        ev.insert(
            "source_file".into(),
            rc.rec_get("source_file")
                .cloned()
                .unwrap_or_else(|| json!("")),
        );
        ev.insert(
            "source_location".into(),
            rc.rec_get("source_location")
                .cloned()
                .unwrap_or(Value::Null),
        );
        ev
    };
    // A Go bare call never names a method: methods are reached through their
    // receivers (Graphify 0.9.102).
    let method_ids: FxHashSet<&str> = edges
        .iter()
        .filter(|e| rs(*e, "relation") == "method")
        .map(|e| rs(e, "target"))
        .chain(
            context_edges
                .iter()
                .filter(|e| s(e, "relation") == "method")
                .map(|e| s(e, "target")),
        )
        .collect();
    // Enum members (`case_of`) and fields/properties (`defines`) are never what
    // a C# `new X()` constructs (#3815, #3888).
    let member_ids: FxHashSet<&str> = edges
        .iter()
        .filter(|e| matches!(rs(*e, "relation"), "case_of" | "defines"))
        .map(|e| rs(e, "target"))
        .chain(
            context_edges
                .iter()
                .filter(|e| matches!(s(e, "relation"), "case_of" | "defines"))
                .map(|e| s(e, "target")),
        )
        .collect();
    // Top-level Elixir module names per file, for scoping unqualified Elixir
    // calls; read from the resolution nodes so an unchanged file's modules stay
    // visible on an incremental rebuild.
    let mut elixir_modules: FxHashMap<String, FxHashSet<String>> = FxHashMap::default();
    for n in nodes {
        if field(n, "_elixir_module").is_some_and(crate::build::truthy)
            && field(n, "source_file").is_some_and(crate::build::truthy)
        {
            elixir_modules
                .entry(crate::python_compat::string(&n["source_file"]))
                .or_default()
                .insert(
                    n.get("label")
                        .map(crate::python_compat::string)
                        .unwrap_or_default(),
                );
        }
    }
    let mut stub_resolver: Option<extractors::csharp::CsharpNameResolver> = None;
    // method id -> owning type id, built on first use.
    let mut method_owner: Option<FxHashMap<&str, &str>> = None;
    let mut member_owner: Option<FxHashMap<&str, &str>> = None;
    // nested type id -> its outer type's label, built on first use.
    let mut outer_type: Option<FxHashMap<&str, &str>> = None;
    // The Go package of every candidate's file, read from disk once per pass.
    let mut go_modules = types::GoModules::new(root);
    // Which classes a bare Kotlin/Java call can reach, built on first use
    // (Graphify 0.9.102, #4935).
    let mut jvm_index: Option<JvmScope<'_>> = None;
    // Method -> declaring class and class -> its supertypes over the edges
    // and the resolution context, for Kotlin `::name` (Graphify 0.9.129,
    // #5926), built on first use.
    let mut kotlin_reference_index: Option<KotlinReferenceIndex> = None;
    // Where a Rust call's path leads, and the inline modules that declare
    // each Rust function (#133).
    let rust_paths = crate::symbol_resolution::RustPaths::default();
    let rust_modules: FxHashMap<&str, &Value> = nodes
        .iter()
        .filter_map(|n| Some((s(n, "id"), field(n, "_rust_fn_modules")?)))
        .collect();
    // The tables borrow from `edges`; new edges are appended after the loop.
    let mut added = vec![];
    for &rc in raw {
        // Bound by an ambiguous absolute import (#3729): never guess a target.
        if rc
            .rec_get("_ambiguous_python_import")
            .is_some_and(crate::build::truthy)
        {
            continue;
        }
        // A name a Python `from` import binds reaches only that name in that
        // module (Graphify 0.9.115, #5229).
        let python_import = rc
            .rec_get("_python_import_binding")
            .and_then(Value::as_array)
            .and_then(|b| b.first())
            .and_then(Value::as_str);
        let python_import_files: Option<FxHashSet<&str>> = python_import.map(|_| {
            rc.rec_get("_python_import_files")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect()
        });
        let callee = python_import.unwrap_or_else(|| rs(rc, "callee"));
        let sf = rs(rc, "source_file");
        if callee.is_empty()
            || is_language_builtin(callee)
            || rc.rec_get("is_member_call") == Some(&Value::Bool(true))
            || rc.rec_get("is_mixin") == Some(&Value::Bool(true))
            || ["bash", "markdown"].contains(&rs(rc, "language"))
            // A Solidity name is visible only through the caller contract's own
            // bases; `resolve_solidity_inherited_calls` binds those (0.9.92,
            // #4379). A corpus-wide match would link `_transfer()` to any
            // contract's `_transfer`.
            || rc.rec_get("solidity_call").is_some_and(crate::build::truthy)
            // A COBOL paragraph name is visible only inside its own program:
            // the program's file and the copybooks it copies, which
            // resolve_cobol_copybook_performs binds (Graphify 0.9.121).
            || rc.rec_get("cobol_perform").is_some_and(crate::build::truthy)
            || (rs(rc, "language") == "go" && extractors::go::PREDECLARED_FUNCS.contains(&callee))
        {
            continue;
        }
        if rc
            .rec_get("is_scoped_call")
            .is_some_and(crate::build::truthy)
        {
            // A Rust `module::function()` binds only through its verified
            // qualifier, EXTRACTED, and never falls through to the bare-name
            // tie-breakers (Graphify 0.9.101, #908).
            let source_of = |id: &str| id_source.get(id).copied().unwrap_or("").to_string();
            let label_of = |id: &str| id_label.get(id).copied().unwrap_or("").to_string();
            let survivors = rust_paths.targets(
                &crate::symbol_resolution::RustScopedCall {
                    qualifier: rs(rc, "scope_qualifier").trim(),
                    path: rs(rc, "rust_scope_path"),
                    caller_file: sf,
                },
                labels.get(callee).map(Vec::as_slice).unwrap_or_default(),
                &crate::symbol_resolution::RustCandidates {
                    source_of: &source_of,
                    label_of: &label_of,
                    modules_of: &|id| rust_modules.get(id).map(|v| (*v).clone()),
                },
            );
            let caller = rs(rc, "caller_nid");
            let qualifier = rs(rc, "scope_qualifier");
            // A path that names a type belongs to the associated-function pass.
            if survivors.len() != 1 && extractors::rust::path_type(qualifier).is_none() {
                let call = crate::rust_unlinked::PathCall {
                    caller,
                    callee,
                    qualifier,
                    root: rs(rc, "rust_scope_path").split("::").next().unwrap_or(""),
                    typ: None,
                    file: sf,
                    line: rs(rc, "source_location"),
                };
                unlinked.extend(call.entry(&rust_paths));
            }
            if let [target] = survivors.as_slice()
                && target != caller
                && existing.insert(pair_ids.pair(caller, target))
            {
                let edge = json!({"source":caller,"target":target,"relation":"calls","context":"call","confidence":"EXTRACTED","confidence_score":1.0,"source_file":sf,"source_location":rc.rec_get("source_location").cloned().unwrap_or(Value::Null),"weight":1.0});
                let Value::Object(edge) = edge else {
                    unreachable!("an edge literal is an object")
                };
                added.push(E::from_object(edge));
            }
            continue;
        }
        let mut cs = labels.get(callee).cloned().unwrap_or_default();
        if cs.is_empty() && merge::case_insensitive(sf) {
            cs = ci.get(&callee.to_lowercase()).cloned().unwrap_or_default();
        }
        if let Some(files) = &python_import_files {
            cs.retain(|c| {
                id_source
                    .get(c.as_str())
                    .and_then(|source| resolution::js_source_path(source, root))
                    .is_some_and(|p| files.contains(p.to_string_lossy().as_ref()))
            });
            // The candidate whose own (unresolved) spelling is the imported
            // file wins over a symlink alias of it (Graphify 0.9.124,
            // fbc8a5da).
            let direct: Vec<String> = cs
                .iter()
                .filter(|c| {
                    id_source.get(c.as_str()).is_some_and(|source| {
                        let walked = crate::detect_ignore::absolute_lexical(&root.join(source));
                        files.contains(walked.to_string_lossy().as_ref())
                    })
                })
                .cloned()
                .collect();
            if !direct.is_empty() {
                cs = direct;
            }
        }
        // Go and JS/TS methods always need a receiver: a bare call never
        // reaches one (JS/TS since Graphify 0.9.134, #6298).
        if rs(rc, "language") == "go" || merge::family(sf) == Some("jsts") {
            cs.retain(|c| !method_ids.contains(c.as_str()));
        }
        // An enum member or a field/property is never a C# call target, nor
        // what `new X()` constructs (#3815, #3888, #4245).
        let csharp_new = rc.rec_get("csharp_new").is_some_and(crate::build::truthy);
        // Java overloads too (Graphify 0.9.112, #5251); a bare Kotlin call
        // has no `lang` and no argument count but can reach a Java class's
        // overloads, so the whole JVM family collapses them.
        if (matches!(rs(rc, "lang"), "csharp" | "java") || merge::family(sf) == Some("jvm"))
            && !csharp_new
            && cs.len() > 1
        {
            let (node_by_id, owner) = overload_index.get_or_insert_with(|| {
                let node_by_id = nodes
                    .iter()
                    .map(|n| (s(n, "id"), n))
                    .collect::<FxHashMap<_, _>>();
                let mut owner = FxHashMap::default();
                let has_arity = |id: &str| {
                    node_by_id.get(id).is_some_and(|n| {
                        n["metadata"].get("arity").is_some()
                            && !crate::extract_members::is_csharp_constructor_node(n)
                            && !crate::extract_members::is_csharp_explicit_interface_node(n)
                    })
                };
                for e in edges.iter() {
                    if rs(e, "relation") == "method" && has_arity(rs(e, "target")) {
                        owner.insert(rs(e, "target").to_string(), rs(e, "source").to_string());
                    }
                }
                for e in context_edges {
                    if s(e, "relation") == "method" && has_arity(s(e, "target")) {
                        owner.insert(s(e, "target").to_string(), s(e, "source").to_string());
                    }
                }
                (node_by_id, owner)
            });
            cs = csharp_collapse_overloads(
                std::mem::take(&mut cs),
                rc.rec_get("arity").and_then(Value::as_i64),
                owner,
                node_by_id,
            );
        }
        if csharp_new || rs(rc, "lang") == "csharp" {
            cs.retain(|c| !member_ids.contains(c.as_str()));
        }
        if csharp_new {
            // Nor does `new X()` construct a method that shares X's name:
            // every `new List<T>()` would bind to a `List()` method (0.9.90).
            let owners = method_owner.get_or_insert_with(|| {
                edges
                    .iter()
                    .filter(|e| rs(*e, "relation") == "method")
                    .map(|e| (rs(e, "target"), rs(e, "source")))
                    .collect::<FxHashMap<_, _>>()
            });
            cs.retain(|c| !owners.contains_key(c.as_str()));
        }
        // A call rescued from an annotation stub (#3888) binds to a same-named
        // class elsewhere only with evidence: an import, or the C# scope.
        let via_stub = rc.rec_get("via_stub") == Some(&Value::Bool(true));
        let mut stub_scope_hit = false;
        if via_stub && rs(rc, "lang") == "csharp" && !cs.is_empty() {
            let resolver = stub_resolver.get_or_insert_with(|| {
                extractors::csharp::CsharpNameResolver::new(nodes, &E::json_slice(edges))
            });
            if let Some(caller_node) = resolver.node_by_id.get(rs(rc, "caller_nid"))
                && let Some(scoped) = resolver.resolve_label(callee, caller_node, sf)
                && cs.contains(&scoped)
            {
                cs = vec![scoped];
                stub_scope_hit = true;
            }
        }
        if let Some(f) = merge::family(sf) {
            cs.retain(|c| {
                merge::family(id_source.get(c.as_str()).copied().unwrap_or(""))
                    .is_none_or(|g| g == f)
            });
        }
        let go_exact = rs(rc, "language") == "go" && !rs(rc, "import_path").is_empty();
        if go_exact {
            cs.retain(|c| {
                go_modules
                    .import_path(Path::new(id_source.get(c.as_str()).copied().unwrap_or("")))
                    .is_some_and(|p| p == rs(rc, "import_path"))
            });
        }
        // An unqualified Elixir call can only reach the caller's own module,
        // Kernel, or a module imported or used in the caller's lexical scope
        // (Graphify c96a743, 48de615, #4001).
        if let Some(scope) = rc.rec_get("elixir_call_scope").filter(|v| !v.is_null()) {
            let scope: FxHashSet<String> = scope
                .as_array()
                .into_iter()
                .flatten()
                .map(crate::python_compat::string)
                .collect();
            cs.retain(|c| {
                elixir_modules
                    .get(id_source.get(c.as_str()).copied().unwrap_or(""))
                    .is_some_and(|mods| mods.iter().any(|m| scope.contains(m)))
            });
            if cs.is_empty() {
                continue;
            }
        }
        if cs.is_empty() {
            continue;
        }
        let caller = rs(rc, "caller_nid");
        let cf = sf_file.get(sf).or_else(|| id_file.get(caller));
        let syms = cf.and_then(|f| symbols.get(f.as_str()));
        let mods = cf.and_then(|f| modules.get(f.as_str()));
        if rc
            .rec_get("kotlin_function_reference")
            .is_some_and(crate::build::truthy)
        {
            let index = kotlin_reference_index.get_or_insert_with(|| {
                let mut index = KotlinReferenceIndex::default();
                let mut add = |relation: &str, source: &str, target: &str| match relation {
                    "method" => {
                        index
                            .owner_of
                            .insert(target.to_string(), source.to_string());
                    }
                    "inherits" | "implements" | crate::watch::CONTEXT_IMPLEMENTS => index
                        .supertypes
                        .entry(source.to_string())
                        .or_default()
                        .push(target.to_string()),
                    _ => {}
                };
                for e in edges.iter() {
                    add(rs(e, "relation"), rs(e, "source"), rs(e, "target"));
                }
                for e in context_edges {
                    add(s(e, "relation"), s(e, "source"), s(e, "target"));
                }
                index
            });
            let same_file: FxHashSet<String> = cs
                .iter()
                .filter(|c| {
                    id_source.get(c.as_str()).copied() == Some(sf)
                        && !index.owner_of.contains_key(c.as_str())
                })
                .cloned()
                .collect();
            cs = index.candidates(
                cs,
                caller,
                callee,
                |id| syms.is_some_and(|s| s.contains(id)),
                &same_file,
            );
            if cs.is_empty() {
                continue;
            }
        } else if merge::family(sf) == Some("jvm") {
            let index = jvm_index.get_or_insert_with(|| JvmScope::new(nodes, &edges[..]));
            cs = index.reachable(cs, caller, callee, |id| {
                syms.is_some_and(|s| s.contains(id))
            });
            if cs.is_empty() {
                continue;
            }
        }
        let has_symbol = |id: &String| syms.is_some_and(|s| s.contains(id.as_str()));
        let has_module = |id: &String| {
            id_file
                .get(id.as_str())
                .is_some_and(|f| mods.is_some_and(|m| m.contains(f.as_str())))
        };
        // C#: an unqualified call binds to a member of the caller's own type
        // first; a partial type's halves live in different files, so after
        // the merge a same-named method elsewhere must not hide the other
        // half's member. Exactly one own-type candidate binds. A type calls
        // for itself in a field or property initializer: its `method` edge to
        // the callee does not stand for that call (Graphify 0.9.133, #6262).
        let mut own_type = vec![];
        let mut type_calls_itself = false;
        if rs(rc, "lang") == "csharp" && !csharp_new {
            let owners = method_owner.get_or_insert_with(|| {
                edges
                    .iter()
                    .filter(|e| rs(*e, "relation") == "method")
                    .map(|e| (rs(e, "target"), rs(e, "source")))
                    .collect::<FxHashMap<_, _>>()
            });
            // A property or indexer accessor's call: its type is the owner
            // (Graphify 0.9.104, #5056).
            let members = member_owner.get_or_insert_with(|| {
                edges
                    .iter()
                    .filter(|e| rs(*e, "relation") == "defines" && rs(*e, "context") == "field")
                    .map(|e| (rs(e, "target"), rs(e, "source")))
                    .collect::<FxHashMap<_, _>>()
            });
            let owner = owners
                .get(caller)
                .or_else(|| members.get(caller))
                .copied()
                .unwrap_or(caller);
            own_type = cs
                .iter()
                .filter(|c| owners.get(c.as_str()) == Some(&owner))
                .cloned()
                .collect();
            type_calls_itself = owner == caller && !own_type.is_empty();
        }
        let (target, evidence) = if cs.len() == 1 {
            (
                cs[0].clone(),
                go_exact || has_symbol(&cs[0]) || has_module(&cs[0]),
            )
        } else if own_type.len() == 1 {
            (own_type[0].clone(), true)
        } else {
            let exact = cs.iter().filter(|c| has_symbol(c)).collect::<Vec<_>>();
            if exact.len() == 1 {
                (exact[0].clone(), true)
            } else {
                let module = cs.iter().filter(|c| has_module(c)).collect::<Vec<_>>();
                if module.len() == 1 {
                    // A module import only proves the caller pulled in the
                    // callee's file, not this symbol: the edge stays INFERRED
                    // (0.9.95, #2945).
                    (module[0].clone(), false)
                } else if csharp_new && !rs(rc, "qualified_prefix").is_empty() {
                    // A qualified construction (`new Outer.Slot()`) names
                    // which Slot it means: the one nested in a type called
                    // Outer, or no edge; a proximity guess over the bare name
                    // would ignore it (0.9.90). A namespace qualifier matches
                    // no outer type and is left to the qualified-call pass.
                    let outers = outer_type.get_or_insert_with(|| {
                        edges
                            .iter()
                            .filter(|e| rs(*e, "relation") == "contains")
                            .map(|e| {
                                (
                                    rs(e, "target"),
                                    id_label.get(rs(e, "source")).copied().unwrap_or(""),
                                )
                            })
                            .collect::<FxHashMap<_, _>>()
                    });
                    let outer = rs(rc, "qualified_prefix").rsplit('.').next().unwrap_or("");
                    let nested = cs
                        .iter()
                        .filter(|c| outers.get(c.as_str()) == Some(&outer))
                        .collect::<Vec<_>>();
                    if nested.len() != 1 {
                        continue;
                    }
                    (nested[0].clone(), false)
                } else {
                    let files = cs
                        .iter()
                        .map(|c| {
                            (
                                c.clone(),
                                json!(id_source.get(c.as_str()).copied().unwrap_or_default()),
                            )
                        })
                        .collect();
                    let Some(target) =
                        crate::paths::disambiguate_ambiguous_candidates(&cs, &files, sf)
                    else {
                        continue;
                    };
                    (target, false)
                }
            }
        };
        // A bare Python name resolves through the caller module's own
        // bindings: a builtin-named callee is a project symbol only when the
        // caller's file imports that exact symbol. Module-import evidence does
        // not count; without a direct import the name is the builtin, so no
        // edge (Graphify 0.9.103, #4989).
        if effective_suffix(sf) == ".py"
            && extractors::base::is_python_builtin_name(callee)
            && !has_symbol(&target)
        {
            continue;
        }
        if id_source
            .get(target.as_str())
            .is_none_or(|sf| sf.is_empty())
            || target == caller
        {
            continue;
        }
        let indirect = rc.rec_get("indirect") == Some(&Value::Bool(true));
        if indirect {
            if !callable.contains(target.as_str()) || classes.contains(target.as_str()) {
                continue;
            }
            let pair = pair_ids.pair(caller, &target);
            if !call_pairs.insert(pair) {
                if let Some(&at) = call_edges.get(&(pair, true)) {
                    repeat_sites.push((at, repeat_site(rc, "INFERRED", 0.85)));
                }
                continue;
            }
        } else {
            let js = [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"]
                .contains(&effective_suffix(sf).as_str());
            if !evidence && js {
                continue;
            }
            if via_stub && !(evidence || stub_scope_hit) {
                continue;
            }
            // A C# `new X()` from a method that also names X in its
            // signature already has a `references` edge to X; only a
            // call-like edge makes this one redundant (Graphify 0.9.126,
            // #5249). A JS/TS call in a module-level anonymous closure has the
            // file as its caller, and the file has an `imports` edge to a
            // symbol it imports: the import is not the call (Graphify 0.9.134,
            // #6297).
            let js_file_call = js && cf.is_some_and(|file| file.as_str() == caller);
            let pair = pair_ids.pair(caller, &target);
            let taken = if csharp_new || type_calls_itself || js_file_call {
                call_pairs.contains(&pair)
            } else {
                existing.contains(&pair)
            };
            if taken {
                if let Some(&at) = call_edges.get(&(pair, false)) {
                    repeat_sites.push((
                        at,
                        if evidence {
                            repeat_site(rc, "EXTRACTED", 1.0)
                        } else {
                            repeat_site(rc, "INFERRED", 0.85)
                        },
                    ));
                }
                continue;
            }
            existing.insert(pair);
            call_pairs.insert(pair);
        }
        let label = id_label.get(target.as_str()).copied().unwrap_or("");
        let constructor =
            !indirect && sf.ends_with(".rs") && !label.is_empty() && !label.ends_with(')');
        if !constructor {
            let pair = pair_ids.pair(caller, &target);
            call_edges.insert((pair, indirect), Err(added.len()));
        }
        let mut edge = json!({"source":caller,"target":target,"relation":if indirect{"indirect_call"}else if constructor{"references"}else{"calls"},"context":if indirect{rc.rec_get("context").and_then(Value::as_str).unwrap_or("argument")}else if constructor{"constructor"}else{"call"},"confidence":if !indirect&&evidence{"EXTRACTED"}else{"INFERRED"},"confidence_score":if !indirect&&evidence{1.0}else{0.85},"source_file":sf,"source_location":rc.rec_get("source_location").cloned().unwrap_or(Value::Null),"weight":1.0});
        tighten(&mut edge);
        let Value::Object(edge) = edge else {
            unreachable!("an edge literal is an object")
        };
        added.push(E::from_object(edge));
    }
    drop(jvm_index);
    let base = edges.len();
    edges.reserve_exact(added.len());
    edges.extend(added);
    crate::build::fold_repeat_sites(edges, base, repeat_sites);
    repoint_go_imports(
        &sf_file,
        edges,
        &mut go_modules,
        &mut existing,
        &mut pair_ids,
    );
    unlinked
}

/// Id texts numbered once for the `(source, target)` pair tables of
/// [`bind_raw_calls`]: a pair is two integers rather than two owned copies of
/// its id strings (Kubernetes holds about 1.6 million pairs at once). Two
/// texts get the same number exactly when they are equal, so every lookup
/// answers as it would on the strings.
#[derive(Default)]
struct PairIds(FxHashMap<Box<str>, u32>);
impl PairIds {
    fn id(&mut self, text: &str) -> u32 {
        if let Some(&id) = self.0.get(text) {
            return id;
        }
        let id = u32::try_from(self.0.len()).expect("fewer than 2^32 distinct ids");
        self.0.insert(text.into(), id);
        id
    }
    fn pair(&mut self, source: &str, target: &str) -> (u32, u32) {
        (self.id(source), self.id(target))
    }
}

/// #3746: repoint intra-module Go `imports_from` edges from the
/// synthetic `go_pkg_<import path>` sink onto the imported package's file
/// nodes. Stdlib and external imports have no file in the corpus and stay
/// sinks. Mirrors the block that follows qualified-call binding in
/// upstream `extract.py`.
fn repoint_go_imports<E: Rec>(
    sf_file: &FxHashMap<&str, String>,
    edges: &mut Vec<E>,
    go_modules: &mut types::GoModules<'_>,
    existing: &mut FxHashSet<(u32, u32)>,
    pair_ids: &mut PairIds,
) {
    let mut go_pkg_files: FxHashMap<String, Vec<String>> = FxHashMap::default();
    let mut ordered: Vec<(&str, &String)> = sf_file
        .iter()
        .filter(|(sf, _)| sf.ends_with(".go"))
        .map(|(sf, id)| (*sf, id))
        .collect();
    // `sf_file` hashes its keys; sort so per-package file order is stable.
    ordered.sort();
    for (sf, fnid) in ordered {
        if let Some(import_path) = go_modules.import_path(Path::new(sf)) {
            go_pkg_files
                .entry(import_path.to_owned())
                .or_default()
                .push(fnid.clone());
        }
    }
    if go_pkg_files.is_empty() {
        return;
    }
    let sinks: FxHashMap<String, &String> = go_pkg_files
        .keys()
        .map(|ip| (extractors::base::make_id(["go", "pkg", ip.as_str()]), ip))
        .collect();
    let sink_of = |e: &E| {
        if rs(e, "relation") == "imports_from" {
            sinks.get(rs(e, "target")).copied()
        } else {
            None
        }
    };
    // Decide every repointed copy first, in edge order and with the same pair
    // checks, so the rewritten list is allocated once at its final length
    // (Kubernetes: about 750,000 copies) instead of doubling beside the old.
    let mut counts = vec![];
    let mut targets: Vec<&String> = vec![];
    for e in edges.iter() {
        let Some(import_path) = sink_of(e) else {
            continue;
        };
        let source = rs(e, "source");
        let before = targets.len();
        for fnid in &go_pkg_files[import_path] {
            if fnid.as_str() == source || !existing.insert(pair_ids.pair(source, fnid)) {
                continue;
            }
            targets.push(fnid);
        }
        counts.push(targets.len() - before);
    }
    let mut rewritten = Vec::with_capacity(edges.len() - counts.len() + targets.len());
    let (mut counts, mut targets) = (counts.into_iter(), targets.into_iter());
    for e in edges.drain(..) {
        if sink_of(&e).is_none() {
            rewritten.push(e);
            continue;
        }
        for fnid in targets.by_ref().take(counts.next().unwrap_or(0)) {
            let mut repointed = e.clone();
            repointed.rec_set_str("target", fnid);
            rewritten.push(repointed);
        }
    }
    *edges = rewritten;
}
pub fn dispatch(r: &Value) -> Result<Value> {
    let action = r["action"].as_str().unwrap_or("extract");
    let path = Path::new(r["path"].as_str().unwrap_or("."));
    let paths =
        serde_json::from_value::<Vec<PathBuf>>(r.get("paths").cloned().unwrap_or(json!([])))
            .map_err(crate::Error::from)?;
    let options: ExtractOptions = serde_json::from_value(r.clone()).map_err(crate::Error::from)?;
    // The single-file and listing actions run as a scan of the folder they
    // are given (the whole-corpus ones begin their own): a path on another
    // machine that a file names is not looked at (GHSA-g6c9-j4vm-mwq4).
    let _scan = matches!(action, "extractor" | "header_kind" | "file" | "collect").then(|| {
        let folder = match (options.root.as_deref(), action) {
            (Some(root), _) => root,
            (None, "collect") => path,
            (None, _) => path.parent().unwrap_or(Path::new(".")),
        };
        crate::fsutil::begin_scan(folder)
    });
    let _named = options
        .root
        .as_deref()
        .filter(|_| action == "file")
        .map(crate::fsutil::name_root);
    Ok(match action {
        "extractor" => json!(get_extractor(path)),
        "header_kind" => json!(header_kind(path, r["objc"] == true)),
        "file" => extract_file(path, options.root.as_deref()),
        "collect" => json!(collect_files(
            path,
            r["follow_symlinks"] == true,
            options.root.as_deref()
        )?),
        "assemble" => assemble(
            &paths,
            r["per_file"].as_array().cloned().unwrap_or_default(),
            &resolved(options.root.as_deref().unwrap_or(Path::new("."))),
            &options,
        )?,
        "incremental" => {
            let (extraction, report) = extract_with_report(&paths, &options)?;
            json!({"extraction": extraction, "report": report})
        }
        _ => extract(&paths, &options)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A run over all files that stops on some of them is made again without
    /// those, which are named; one that no single file explains fails alone.
    #[test]
    fn a_pass_that_fails_on_some_files_runs_without_them() {
        let paths: Vec<PathBuf> = (0..9).map(|i| PathBuf::from(format!("f{i}.py"))).collect();
        let run = |stops: &(dyn Fn(&[PathBuf]) -> bool + Sync), paths: &[PathBuf]| {
            isolated(
                paths,
                &ExtractOptions::default(),
                |paths, _| {
                    assert!(!stops(paths), "a pass stops");
                    Ok(json!({"nodes": paths, "failed_sources": ["other.py"]}))
                },
                add_failed_sources,
            )
        };
        let has = |paths: &[PathBuf], name: &str| paths.iter().any(|p| p.ends_with(name));
        let whole = run(&|_| false, &paths).unwrap();
        assert_eq!(whole["nodes"].as_array().unwrap().len(), 9);
        assert_eq!(whole["failed_sources"], json!(["other.py"]));
        for culprits in [
            vec!["f3.py"],
            vec!["f0.py", "f8.py"],
            vec!["f4.py", "f5.py"],
        ] {
            let result = run(&|paths| culprits.iter().any(|c| has(paths, c)), &paths).unwrap();
            let mut failed: Vec<_> = result["failed_sources"].as_array().unwrap()[1..].to_vec();
            failed.sort_by_key(|path| path.to_string());
            assert_eq!(json!(failed), json!(culprits));
            assert_eq!(
                result["nodes"].as_array().unwrap().len(),
                9 - culprits.len()
            );
        }
        let one = run(&|paths| has(paths, "f0.py"), &paths[..1]).unwrap();
        assert_eq!(one["failed_sources"], json!(["other.py", "f0.py"]));
        assert!(run(&|paths| has(paths, "f0.py") && has(paths, "f8.py"), &paths).is_err());
        assert!(run(&|_| true, &paths).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn relocated_cache_preserves_walked_roots_and_file_symlinks() {
        let _serial = extractors::parse_cache::test_serial();
        let temp = tempfile::tempdir().unwrap();
        // Start on the physical path as well as testing explicit aliases below.
        // macOS's implicit /var -> /private/var alias otherwise makes every
        // cached source a root marker and misses ordinary relative sources.
        let physical = temp.path().canonicalize().unwrap();
        let mut roots = Vec::new();
        for name in ["original", "relocated"] {
            let root = physical.join(name);
            std::fs::create_dir_all(root.join("sub")).unwrap();
            std::fs::write(root.join("real.py"), "def value():\n    return 1\n").unwrap();
            std::os::unix::fs::symlink(root.join("real.py"), root.join("sub/link.py")).unwrap();
            let alias = physical.join(format!("{name}-alias"));
            std::os::unix::fs::symlink(&root, &alias).unwrap();
            roots.extend([root, alias]);
        }
        for (i, source) in roots.iter().enumerate() {
            for (j, target) in roots.iter().enumerate() {
                let cache_root = temp.path().join(format!("cache-{i}-{j}"));
                let run = |root: &Path, use_cache| {
                    extract(
                        &[root.join("real.py"), root.join("sub/link.py")],
                        &ExtractOptions {
                            root: Some(root.into()),
                            cache_root: Some(cache_root.clone()),
                            use_cache,
                            parallel: false,
                            ..Default::default()
                        },
                    )
                    .unwrap()
                };
                run(source, true);
                assert_eq!(
                    run(target, false),
                    run(target, true),
                    "cache moved from {source:?} to {target:?}"
                );
            }
        }
    }

    /// Assembly's record path (edges as compact records from raw-call binding
    /// on: bound calls, repointed Go imports, the Python member pass, the Rust
    /// `use` group drop and `finish`) gives byte for byte the extraction of
    /// the JSON path, cold and from the cache, and with the intermediate output.
    #[test]
    fn record_edges_extract_exactly_like_json_edges() {
        let _serial = extractors::parse_cache::test_serial();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let write = |rel: &str, text: &str| {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        };
        write("go.mod", "module example.com/demo\n\ngo 1.22\n");
        let mut paths = vec![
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
                "c/c.go",
                "package c\n\nimport \"example.com/demo/a\"\n\nfunc Cee() int { return a.Beta() + Helper() }\n\nfunc Helper() int { return 2 }\n",
            ),
            write(
                "py/models.py",
                "class Base:\n    def run(self):\n        return 1\n\n\nclass Child(Base):\n    def go(self):\n        return self.run()\n",
            ),
            write(
                "py/app.py",
                "import models\nfrom models import Child\n\n\ndef main():\n    c = Child()\n    models.Base().run()\n    return c.go()\n",
            ),
            write(
                "src/lib.rs",
                "use std::collections::{HashMap, HashSet};\n\npub struct S;\n\nimpl S {\n    pub fn new() -> Self { S }\n    pub fn f(&self) -> usize { self.g() }\n    fn g(&self) -> usize { 1 }\n}\n\npub fn make() -> S { S::new() }\n",
            ),
        ];
        paths.sort();
        let run = |json_only: bool, use_cache: bool, include_intermediate: bool| {
            crate::resolver_registry::JSON_ONLY.with(|f| f.set(json_only));
            let out = extract(
                &paths,
                &ExtractOptions {
                    root: Some(root.clone()),
                    cache_root: Some(root.join("cache")),
                    use_cache,
                    include_intermediate,
                    parallel: false,
                    ..Default::default()
                },
            );
            crate::resolver_registry::JSON_ONLY.with(|f| f.set(false));
            serde_json::to_string(&out.unwrap()).unwrap()
        };
        for (use_cache, intermediate) in
            [(false, false), (true, false), (true, false), (false, true)]
        {
            let json = run(true, use_cache, intermediate);
            let records = run(false, use_cache, intermediate);
            assert_eq!(
                records, json,
                "cache {use_cache}, intermediate {intermediate}"
            );
        }
        // The fixture reaches the passes the record path runs.
        let out: Value = serde_json::from_str(&run(false, false, false)).unwrap();
        let edges = out["edges"].as_array().unwrap();
        assert!(edges.iter().any(|e| e["relation"] == "calls"));
        assert!(edges.iter().any(|e| {
            e["relation"] == "imports_from"
                && e["target"]
                    .as_str()
                    .is_some_and(|t| !t.starts_with("go_pkg"))
        }));
        assert!(edges.iter().all(|e| e["_origin"] == "ast"));
    }

    /// Assembly over compact per-file results (node and raw-call records as
    /// `Attributes`) gives byte for byte the extraction over JSON results, for
    /// every language pass that reads them, cold, from the cache (all hits)
    /// and with the intermediate output; the cache entries are the same bytes.
    #[test]
    fn per_file_records_extract_exactly_like_json_results() {
        let _serial = extractors::parse_cache::test_serial();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let write = |rel: &str, text: &str| {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        };
        write("go.mod", "module example.com/demo\n\ngo 1.22\n");
        let mut paths = vec![
            write(
                "a/a.go",
                "package a\n\nimport \"example.com/demo/b\"\n\ntype Thing struct{ B b.Item }\n\nfunc Alpha() int { return b.Make().N }\n",
            ),
            write(
                "b/b.go",
                "package b\n\ntype Item struct{ N int }\n\nfunc Make() Item { return Item{} }\n",
            ),
            write("py/pkg/__init__.py", ""),
            write(
                "py/pkg/models.py",
                "class Base:\n    def run(self):\n        return 1\n\n\nclass Child(Base):\n    def go(self):\n        return self.run()\n",
            ),
            write(
                "py/app.py",
                "from pkg import models\nfrom pkg.models import Child\n\n\ndef main():\n    models.Base().run()\n    return Child().go()\n",
            ),
            write("scripts/lib.sh", "#!/bin/bash\nhelper() {\n  echo hi\n}\n"),
            write(
                "scripts/main.sh",
                "#!/bin/bash\nsource ./lib.sh\nmain() {\n  helper\n}\nmain\n",
            ),
            write(
                "k/A.kt",
                "package demo.k\n\nclass A {\n    fun f(): Int = 1\n}\n",
            ),
            write(
                "k/B.kt",
                "package demo.other\n\nimport demo.k.A\n\nfun g(): Int = A().f()\n",
            ),
            write(
                "cs/P1.cs",
                "namespace N {\n  public partial class P {\n    public void A() { B(); }\n  }\n}\n",
            ),
            write(
                "cs/P2.cs",
                "namespace N {\n  public partial class P {\n    public void B() { }\n  }\n}\n",
            ),
            write("sw/S.swift", "struct S {\n    func a() {}\n}\n"),
            write("sw/E.swift", "extension S {\n    func f() { a() }\n}\n"),
            write("tf/main.tf", "module \"m\" {\n  source = \"./mod\"\n}\n"),
            write("tf/mod/main.tf", "variable \"x\" {}\n"),
            write(
                "j/p/A.java",
                "package p;\n\npublic class A {\n    public void f() {}\n}\n",
            ),
            write(
                "j/q/B.java",
                "package q;\n\nimport p.A;\n\nclass B {\n    void g() { new A().f(); }\n}\n",
            ),
            write(
                "ph/A.php",
                "<?php\nnamespace P;\n\nclass A {\n    public function f() {}\n}\n",
            ),
            write(
                "ph/B.php",
                "<?php\nnamespace Q;\n\nuse P\\A;\n\nclass B {\n    public function g() { (new A())->f(); }\n}\n",
            ),
            write(
                "src/lib.rs",
                "pub struct S;\n\nimpl S {\n    pub fn f(&self) -> usize { self.g() }\n    fn g(&self) -> usize { 1 }\n}\n",
            ),
        ];
        paths.sort();
        let cache_files = |dir: &Path| {
            let mut files = std::collections::BTreeMap::new();
            let mut stack = vec![dir.to_path_buf()];
            while let Some(d) = stack.pop() {
                for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        stack.push(path);
                    } else if path.extension().is_some_and(|e| e == "json")
                        && !path.ends_with("stat-index.json")
                    {
                        files.insert(
                            path.strip_prefix(dir).unwrap().to_path_buf(),
                            std::fs::read(&path).unwrap(),
                        );
                    }
                }
            }
            files
        };
        let run = |json_only: bool, cache: &str, use_cache: bool, include_intermediate: bool| {
            crate::resolver_registry::JSON_ONLY.with(|f| f.set(json_only));
            let out = extract(
                &paths,
                &ExtractOptions {
                    root: Some(root.clone()),
                    cache_root: Some(root.join(cache)),
                    use_cache,
                    include_intermediate,
                    parallel: false,
                    ..Default::default()
                },
            );
            crate::resolver_registry::JSON_ONLY.with(|f| f.set(false));
            serde_json::to_string(&out.unwrap()).unwrap()
        };
        for (use_cache, intermediate) in [(true, false), (true, false), (true, true), (false, true)]
        {
            let json = run(true, "cache-json", use_cache, intermediate);
            let records = run(false, "cache-records", use_cache, intermediate);
            assert_eq!(
                records, json,
                "cache {use_cache}, intermediate {intermediate}"
            );
            assert_eq!(
                cache_files(&root.join("cache-records")),
                cache_files(&root.join("cache-json"))
            );
        }
        // The fixture reaches the per-file passes: Go type references, Bash
        // sources, Kotlin imports, the C# partial merge and bound calls.
        let out: Value = serde_json::from_str(&run(false, "cache-check", false, false)).unwrap();
        let edges = out["edges"].as_array().unwrap();
        assert!(edges.iter().any(|e| e["relation"] == "calls"));
        assert!(edges.iter().any(|e| {
            e["source_file"]
                .as_str()
                .is_some_and(|f| f.ends_with(".sh"))
                && e["relation"] != "contains"
        }));
        assert!(
            !cache_files(&root.join("cache-records")).is_empty(),
            "the cache holds entries"
        );
    }

    #[test]
    fn workspace_build_outputs_do_not_change_source_graphs_or_call_evidence() {
        let _serial = extractors::parse_cache::test_serial();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let package = root.join("packages/lib");
        std::fs::create_dir_all(package.join("src")).unwrap();
        std::fs::create_dir(root.join("app")).unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{"private":true,"workspaces":["packages/*"]}"#,
        )
        .unwrap();
        std::fs::write(
            package.join("package.json"),
            r#"{"name":"@fixture/lib","main":"./dist/index.js","types":"./dist/index.d.ts"}"#,
        )
        .unwrap();
        let paths = vec![package.join("src/index.ts"), root.join("app/main.ts")];
        std::fs::write(&paths[0], "export function perform() { return 42; }\n").unwrap();
        std::fs::write(
            &paths[1],
            "import { perform } from '@fixture/lib';\nexport function run() { return perform(); }\n",
        )
        .unwrap();
        let options = ExtractOptions {
            root: Some(root.clone()),
            use_cache: false,
            receiver_resolution: true,
            parallel: false,
            ..Default::default()
        };
        let clean = extract(&paths, &options).unwrap();
        assert!(clean["edges"].as_array().unwrap().iter().any(|edge| {
            edge["source"] == "app_main_run"
                && edge["target"] == "packages_lib_src_index_perform"
                && edge["relation"] == "calls"
        }));
        std::fs::create_dir(package.join("dist")).unwrap();
        std::fs::write(
            package.join("dist/index.js"),
            "export function perform() { return 42; }\n",
        )
        .unwrap();
        std::fs::write(
            package.join("dist/index.d.ts"),
            "export declare function perform(): number;\n",
        )
        .unwrap();
        for parallel in [false, true] {
            let options = ExtractOptions {
                parallel,
                max_workers: Some(2),
                ..options.clone()
            };
            assert_eq!(extract(&paths, &options).unwrap(), clean);
        }
    }

    /// The Markdown sidecar of a converted Office document sits in the output
    /// folder, outside the scan root when the output folder is: its nodes and
    /// edges are the same wherever that folder is, one folder up from the
    /// root or more than three, and no id or source names the folder.
    #[test]
    fn converted_sidecars_do_not_depend_on_the_output_folder() {
        let _serial = extractors::parse_cache::test_serial();
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let root = base.join("w/x/y/z/repo");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("app.py"), "def parse_all():\n    return 1\n").unwrap();
        let run = |output: &Path| {
            let converted = output
                .join(crate::paths::OUT_DIR.as_str())
                .join("converted");
            std::fs::create_dir_all(&converted).unwrap();
            let sidecar = converted.join("notes_0a1b2c3d.md");
            std::fs::write(
                &sidecar,
                "<!-- converted from notes.docx -->\n\n# Release notes\n\nThe parser reads every file.\n\n\
                 ## Usage\n\nCall `parse_all()` from the command line.\n\n## Sheet: Sheet1\n| a | b |\n| --- | --- |\n| 1 | 2 |\n",
            )
            .unwrap();
            let out = extract(
                &[root.join("app.py"), sidecar],
                &ExtractOptions {
                    root: Some(root.clone()),
                    cache_root: Some(output.to_path_buf()),
                    parallel: false,
                    ..Default::default()
                },
            )
            .unwrap();
            serde_json::to_string(&json!({"nodes": out["nodes"], "edges": out["edges"]})).unwrap()
        };
        // One folder up from the root, and five (the far spelling until now).
        let near = run(&base.join("w/x/y/z/outnear"));
        let far = run(&base.join("outfar"));
        for (name, graph) in [("near", &near), ("far", &far)] {
            assert!(graph.contains("ext_notes_0a1b2c3d_md"), "{name}: {graph}");
            assert!(
                !graph.contains("outnear") && !graph.contains("outfar"),
                "{name}: {graph}"
            );
        }
        assert_eq!(near, far);
    }

    /// A file whose reading takes longer than its time is left out and named,
    /// as one that nests too deep; the next one has its own time.
    #[test]
    fn a_file_past_its_time_is_left_out() {
        let temp = tempfile::tempdir().unwrap();
        let fields = (0..400)
            .map(|i| format!("  Other{i} field{i};\n"))
            .collect::<String>();
        for (name, text, nodes) in [
            ("Many.java", format!("class Many {{\n{fields}}}\n"), 400),
            // Read by patterns: the clock is looked at for each match.
            ("one.dart", "// A class.\nclass A {}\n".into(), 1),
        ] {
            let path = temp.path().join(name);
            std::fs::write(&path, text).unwrap();
            {
                let _over = extractors::base::FileTime::of(std::time::Duration::ZERO);
                let refused = extract_file_here(&path, None);
                assert_eq!(
                    refused["error"], "reading the file takes too long",
                    "{name}"
                );
                assert_eq!(refused[CONTENT_FAILURE], true);
                assert_eq!(refused["nodes"], json!([]));
            }
            let read = extract_file_here(&path, None);
            assert!(read.get("error").is_none(), "{name}: {}", read["error"]);
            assert!(read["nodes"].as_array().unwrap().len() > nodes, "{name}");
        }
    }

    /// The failed sources whose failure their content decides: a YAML file
    /// the parser refuses, a pyproject.toml without a package name. A JSON
    /// file over the 1 MiB limit is skipped, not failed (Graphify 0.9.115). A file that cannot be read (here it is gone
    /// when it is extracted) fails in a way a retry may pass, and a file that
    /// extracts is in neither list.
    #[test]
    fn content_failures_are_told_from_failures_a_retry_may_pass() {
        let _serial = extractors::parse_cache::test_serial();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let write = |name: &str, text: &str| {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        };
        let big = write(
            "big.json",
            &format!("{{\"data\": \"{}\"}}\n", "x".repeat(1_100_000)),
        );
        let tabbed = write("tabbed.yaml", "a:\n\tb: 1\n");
        let nameless = write("tools/pyproject.toml", "[tool.black]\nline-length = 100\n");
        let good = write("app.py", "def run():\n    return 1\n");
        let gone = root.join("gone.py");
        let paths = [
            big.clone(),
            tabbed.clone(),
            nameless.clone(),
            good,
            gone.clone(),
        ];
        let spelled = |paths: &[&PathBuf]| {
            let mut paths = paths
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>();
            paths.sort();
            json!(paths)
        };
        let sorted = |value: &Value| {
            let mut paths = value.as_array().unwrap().clone();
            paths.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            json!(paths)
        };
        let out = extract(
            &paths,
            &ExtractOptions {
                root: Some(root.clone()),
                parallel: false,
                use_cache: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            sorted(&out["failed_sources"]),
            spelled(&[&tabbed, &nameless, &gone])
        );
        assert_eq!(
            sorted(&out["content_failed_sources"]),
            spelled(&[&tabbed, &nameless])
        );
    }

    /// 0.1.21 review (r3): a stub's `origin_file` on another machine is
    /// blanked with the other paths during a scan, and the single-file
    /// action runs as a scan of the file's folder.
    #[test]
    fn origin_files_on_another_machine_are_blanked() {
        let dir = tempfile::tempdir().unwrap();
        let _scan = crate::fsutil::begin_scan(dir.path());
        let value = strip_remote_paths(json!({"nodes":[
            {"id":"a","origin_file":"//host/share/lib.rs"},
            {"id":"b","origin_file":"src/lib.rs"}
        ]}));
        assert_eq!(value["nodes"][0]["origin_file"], "");
        assert_eq!(value["nodes"][1]["origin_file"], "src/lib.rs");
        let file = dir.path().join("a.py");
        std::fs::write(&file, "def f():\n    return 1\n").unwrap();
        let out = dispatch(&json!({"action":"file","path": file.to_string_lossy()})).unwrap();
        assert!(
            out["nodes"].as_array().is_some_and(|n| !n.is_empty()),
            "{out}"
        );
    }

    /// A library caller on a smaller stack than the parse stack gets an
    /// error when the system refuses every parse thread, rather than the
    /// files being extracted on its own stack, in parallel and sequential
    /// runs. On a parse-stack thread (the program's command thread) the
    /// files are extracted there.
    #[test]
    fn refused_parse_threads_are_an_error_off_the_parse_stack() {
        struct Allow;
        impl Drop for Allow {
            fn drop(&mut self) {
                crate::par::REFUSE_SPAWNS.with(|refuse| refuse.set(false));
            }
        }
        let _serial = extractors::parse_cache::test_serial();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let paths = (0..24)
            .map(|i| {
                let path = root.join(format!("m{i}.py"));
                std::fs::write(&path, format!("def f{i}():\n    return {i}\n")).unwrap();
                path
            })
            .collect::<Vec<_>>();
        let run = |parallel: bool| {
            extract(
                &paths,
                &ExtractOptions {
                    root: Some(root.clone()),
                    cache_root: Some(root.join("graphicle-out")),
                    use_cache: false,
                    parallel,
                    max_workers: Some(4),
                    ..Default::default()
                },
            )
        };
        let labels = |out: &Value| {
            out["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|n| n["label"].as_str())
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        assert!(!crate::par::on_parse_stack());
        {
            crate::par::REFUSE_SPAWNS.with(|refuse| refuse.set(true));
            let _allow = Allow;
            for parallel in [true, false] {
                assert!(
                    run(parallel).is_err(),
                    "parallel {parallel}: extracted on the caller's stack"
                );
            }
        }
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(crate::par::PARSE_STACK)
                .spawn_scoped(scope, || {
                    crate::par::mark_parse_stack();
                    crate::par::REFUSE_SPAWNS.with(|refuse| refuse.set(true));
                    for parallel in [true, false] {
                        let out = run(parallel).unwrap();
                        let labels = labels(&out);
                        for i in [0, 23] {
                            assert!(
                                labels.iter().any(|l| l.starts_with(&format!("f{i}("))),
                                "parallel {parallel}: f{i} missing from {labels:?}"
                            );
                        }
                    }
                })
                .unwrap()
                .join()
                .unwrap();
        });
    }
}
