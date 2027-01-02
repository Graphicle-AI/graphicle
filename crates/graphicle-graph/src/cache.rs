// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/cache.py, graphify/extract.py
//! Port of graphify/cache.py: owned per-run cache state with explicit flush.
//! The native release has its own AST version; semantic entries retain their
//! original content/prompt namespaces so compatible extraction is reusable.
pub use crate::cache_paths::*;
use crate::{Result, paths, python_compat, python_json};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
/// Bump when AST cache-key semantics change independently of the package
/// version; 12 carries the extraction changes of Graphify 0.9.104-0.9.112
/// ported so far (upstream schemas 40-48: Solidity `_`/case-distinct ids,
/// typed-receiver and `using`-attached calls; C# constructors and accessor,
/// indexer and operator members; Markdown namespace and called-member
/// mentions; the destructured CommonJS barrel require keys; Python subscript
/// annotations counted once; PHP routes; `_x`/`x` twins in module-level
/// declarations and PHP, Java, Kotlin and Dart members; variadic parameter
/// types; Dart legacy typedefs; SQL comma joins, database links, EDITIONABLE
/// DDL and empty ids; the Go package path in the type table); 11 carries the extraction changes of Graphify 0.9.96-0.9.103
/// (upstream schemas 26-39; 38 and 39 in 0.9.103: C# preprocessor blanking,
/// Solidity event, error and library calls, YAML merge order, Markdown
/// namespace and member mentions; also JS/TS receiver-shadow and `new`
/// stamps on raw calls and TypeScript import types; earlier: Zig and Dart
/// records, Python injected fields and
/// method results, C# owner labels and constructors, Go composite literals,
/// sibling-file and cross-package receivers, unique declaration ids at
/// every file-stem mint site, PHP class-constant references, R, Elixir,
/// Dart, Fortran, Scala and Terraform records, Rust call resolution, C++
/// alias and split-header owners, Solidity imports, Kotlin, and the
/// case-preserving cache keys of #4925); 10 carries the extraction changes
/// of Graphify 0.9.92-0.9.95
/// (upstream schemas 17-25: pytest fixture markers, Python module-level class
/// salting, TS `this.field` from any method, Solidity arity and inherited-call
/// records, Go and Rust case-distinct ids, Kotlin `typealias`, C# `delegate`,
/// Swift `macro`, Rust `use` of sibling `mod`s, Dart `typedef`, Metal/CUDA
/// qualifiers, `extern "C"` headers, Obsidian vault-relative wikilinks,
/// CommonJS `require` bindings, SQL brackets, routine bodies, `GO` and
/// recovered tables, structural YAML, Objective-C `NS_CLOSED_ENUM`, Python,
/// Go, C++ and Rust type aliases, C# overloads and package.json `declares`);
/// 9 carries the per-file record fields of Graphify 0.9.89-0.9.91
/// (upstream schemas 13-16: Go and PHP receiver type tables and member
/// receivers, `_callable`/`_callable_class` markers on Go and Objective-C
/// declarations, Objective-C NS_ENUM/NS_OPTIONS, generic type parameters that
/// no longer mint stubs, C# `_`/case-distinct ids and receiver markers, TS
/// class field tables, Go generic receivers and Rust `use` names); 8 carries
/// the per-file record fields of Graphify 0.9.78-0.9.88
/// (upstream schemas 6-12: Python typed receivers, `self.X` bindings, opaque
/// bases, `super(args)` and property reads, C# `type_path`, receiver chains and
/// return tables, Java receiver chains and `_java_ret`, Rust `use` groups,
/// quoted-include provenance) and records the target files an entry's edges
/// resolved to; 7 invalidated records whose source paths leaked a walked
/// directory alias when the extraction root was canonicalized (6 added
/// receiver shadows).
///
/// 13 carries the extraction changes ported from Graphify 0.9.106 to
/// 0.9.120 in Graphicle 0.1.21: JS namespace-import facts, Java static
/// fields, overload ids and arity metadata, Lombok getters, C angle-include
/// spellings, Rust impl-member and Ruby/Lua/Scala/Elixir/Objective-C twin
/// ids, PL/SQL package members and T-SQL writes, Kotlin receiver types,
/// Python sys.path entries and parameter and local-import shadowing, C#
/// static-member chains and contextual names, VB.NET multi-line strings,
/// COBOL `GO TO`, Go receiver and package-type fixes, and the Python
/// syntax facts the import-guided pass keeps.
///
/// 14 carries the extraction changes ported from Graphify 0.9.105 to
/// 0.9.128 in the release after 0.1.24: C++ lookup scopes, member records,
/// conditional initializers, twins, std stubs and qualified type refs; C#
/// extension calls and nested type names; nested type ids and type paths in
/// every language but Ruby; Markdown file citations; Python import-bound
/// calls, enclosing-scope shadowing, PEP 695 parameters and `@overload`
/// locations; TypeScript property aliases and paths, tagged templates, local
/// callables, scoped import aliases, destructured methods, indexed-access
/// properties and generic parameters; Bash caller variables, load order and
/// GitHub Actions run steps; Liquid, CSS and Shopify theme JSON; stylesheet
/// references; Swift switch modifiers; Dart and Rust generic parameters;
/// VB.NET cross-file calls; Java constructors; and Go vendored imports and
/// blank functions.
///
/// 15 carries the extraction changes ported from Graphify 0.9.129 to
/// 0.9.131: Python overload placement, constructor receivers, package
/// re-exports and repeated call sites; TypeScript static factories and
/// shadowed type receivers; Java method references, scoped type names,
/// overload arity, enum constant calls, anonymous classes, package-qualified
/// calls and class initializers; Kotlin function references, negated
/// receivers, bare superclasses and chained recursion; Go embedded field
/// names; C and C++ nested and namespace-qualified calls and constructor
/// initializer lists; Objective-C selectors and Foundation enum headers;
/// Arduino sketches; Markdown image embeds; and SQL routine lines.
///
/// 16 carries those of Graphify 0.9.132: Go factory returns, composite
/// literal receivers and handler-table method values; Kotlin overload
/// nodes, local functions, typealias references and explicit backing
/// fields; Python local bindings, dotted module calls and `and
/// TYPE_CHECKING` guards; TypeScript `super`/`this`/`new` receivers; PHP
/// nullsafe calls, scoped receiver types and closure scopes; Markdown
/// comment headings and wikilink predicates; and partial-extraction
/// records.
///
/// 17 changes no rule of the engine: the `graphicle` program read some
/// languages with another library's copy of their grammar until then
/// ([`crate::grammar_packs::foreign_grammars`]), and what it kept is read
/// again.
///
/// 18 carries the extraction changes of Graphify 0.9.133: Java qualified
/// constructor calls; Kotlin `super` calls, local objects, chained calls and
/// callback parameters; Rust struct-literal and factory receivers with
/// function return types; C# initializer calls; Pascal's text fallback;
/// Objective-C dot receivers; Python submodule imports, local receivers and
/// module-qualified annotations; and TypeScript static factory returns on
/// class nodes.
///
/// 19 carries the extraction changes of Graphify 0.9.134 to 0.9.137: Dart
/// function bodies; OCaml definitions by module; PowerShell scope modifiers;
/// Zig, Rust, Scala and Ruby receivers by type; bare JavaScript and
/// TypeScript calls; the Blood language; and constructions that end on the
/// constructor in Python, JavaScript, TypeScript, PHP and Ruby.
///
/// 20 carries the module each Rust path call names, the inline modules that
/// declare a Rust function, the calls on Rust trait objects, and the Rust
/// path calls that are only counted (#133).
pub const AST_CACHE_SCHEMA: i64 = 20;
/// Where an AST entry lists the `target_file` stamps that named an existing
/// file when it was written; a hit whose target is gone is a miss (#4185).
pub const CACHED_TARGETS_KEY: &str = "_cached_target_files";
/// `_salted_key`: the on-disk key of an entry whose validity depends on more
/// than the file's bytes (a file the project remaps to another language,
/// #2961); without a salt, the content hash itself.
pub fn salted_key(hash: &str, salt: Option<&str>) -> String {
    match salt.filter(|s| !s.is_empty()) {
        None => hash.to_string(),
        Some(salt) => format!("{:x}", Sha256::digest(format!("{hash}:{salt}").as_bytes())),
    }
}
/// `_grammar_fingerprint` over `(name, version)` pairs: the first 12 hex
/// digits of the SHA-256 of the sorted `name==version` list, `"none"` for an
/// empty set.
pub fn grammar_fingerprint_of(parts: impl IntoIterator<Item = (String, String)>) -> String {
    let mut parts = parts
        .into_iter()
        .map(|(name, version)| format!("{}=={version}", name.to_lowercase()))
        .collect::<Vec<_>>();
    if parts.is_empty() {
        return "none".into();
    }
    parts.sort();
    format!("{:x}", Sha256::digest(parts.join(";").as_bytes()))[..12].into()
}
/// The tree-sitter runtime and grammar crates the engine pins, from its own
/// `Cargo.lock` (vendored `graphicle-tree-sitter-*` crates included).
/// Upstream fingerprints the installed `tree-sitter-*` distributions; the
/// native links its grammars statically, so the versions it is built with are
/// its grammar set (a grammar pack must match the pinned grammar exactly, see
/// `grammar_packs`). A workspace that embeds the engine resolves its own lock
/// (the `graphicle` program links tree-sitter 0.27), which this list does not
/// see.
pub fn compiled_grammars() -> Vec<(String, String)> {
    const LOCK: &str = include_str!("../Cargo.lock");
    let grammar = |name: &str| {
        let name = name.strip_prefix("graphicle-").unwrap_or(name);
        name == "tree-sitter" || name.starts_with("tree-sitter-") || name.starts_with("tree_sitter")
    };
    let mut out = vec![];
    let mut name = None;
    for line in LOCK.lines().map(str::trim) {
        if line == "[[package]]" {
            name = None;
        } else if let Some(value) = line.strip_prefix("name = ") {
            name = Some(value.trim_matches('"'));
        } else if let Some(value) = line.strip_prefix("version = ")
            && let Some(package) = name.take()
            && grammar(package)
        {
            out.push((package.to_string(), value.trim_matches('"').to_string()));
        }
    }
    out
}
/// The grammar set this build's AST entries depend on (#4236), memoised.
pub fn grammar_fingerprint() -> &'static str {
    static FINGERPRINT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    FINGERPRINT.get_or_init(|| grammar_fingerprint_of(compiled_grammars()))
}
/// `_target_file_present`: `target` (relative ones under `root`) is a file.
pub fn target_file_present(target: &str, root: &Path) -> bool {
    // A stamp naming another machine, or a link to one, is never checked
    // (GHSA-g6c9-j4vm-mwq4).
    // Off the project's own share, too, outside a scan (as
    // [`ExtractionCache::parse_located`] checks the stamps it reads).
    let path = root.join(target);
    !crate::fsutil::leaves_share(crate::fsutil::share_home(root).as_deref(), &path)
        && crate::fsutil::may_follow(&path)
        && path.is_file()
}
/// The path a `target_file` stamp names (relative ones under `root`).
pub fn target_file_path(target: &str, root: &Path) -> std::path::PathBuf {
    let candidate = Path::new(target);
    if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    }
}
/// `_present_target_files`: the edges' `target_file` stamps that name an
/// existing file, sorted and distinct.
pub fn present_target_files(result: &Value, root: &Path) -> Vec<String> {
    let mut present = BTreeSet::new();
    for edge in ar(&result["edges"]) {
        if let Some(target) = edge.get("target_file").and_then(Value::as_str)
            && !target.is_empty()
            && !present.contains(target)
            && target_file_present(target, root)
        {
            present.insert(target.to_string());
        }
    }
    present.into_iter().collect()
}
pub const MTIME_GRANULARITY_NS: i64 = 2_000_000_000;
pub fn clock_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}
pub fn body_content(bytes: &[u8]) -> Vec<u8> {
    static FENCE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?m)^---[ \t]*\r?$").unwrap());
    let text = String::from_utf8_lossy(bytes);
    let re = &*FENCE;
    let Some(open) = re.find(&text).filter(|m| m.start() == 0) else {
        return bytes.into();
    };
    let Some(close) = re.find_at(&text, open.end()) else {
        return bytes.into();
    };
    text[close.start() + 3..].as_bytes().into()
}
pub fn prompt_fingerprint(text: &str) -> String {
    let normalized = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .map(|l| l.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f')))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "{:x}",
        Sha256::digest(
            normalized
                .trim_matches(|c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'))
                .as_bytes()
        )
    )[..12]
        .into()
}
pub fn mtime_granularity(raw: Option<&str>) -> i64 {
    let parsed = raw.unwrap_or("").trim().parse::<f64>();
    match parsed {
        Ok(n) if n >= 0.0 && n.is_finite() => (n * 1_000_000.0) as i64,
        _ => MTIME_GRANULARITY_NS,
    }
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct Stat {
    pub size: u64,
    pub mtime_ns: i64,
}
impl Stat {
    pub fn read(path: &Path) -> std::io::Result<Self> {
        let m = fs::metadata(path)?;
        if !m.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        #[cfg(unix)]
        let mtime_ns = {
            use std::os::unix::fs::MetadataExt;
            m.mtime()
                .saturating_mul(1_000_000_000)
                .saturating_add(m.mtime_nsec())
        };
        #[cfg(not(unix))]
        let mtime_ns = match m.modified()?.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_nanos() as i64,
            Err(e) => -(e.duration().as_nanos() as i64),
        };
        Ok(Self {
            size: m.len(),
            mtime_ns,
        })
    }
}
pub fn stat_fresh(entry: &Value, st: Stat, granularity: i64) -> bool {
    entry.is_object()
        && entry["size"] == json!(st.size)
        && entry["mtime_ns"] == json!(st.mtime_ns)
        && entry["indexed_at_ns"]
            .as_i64()
            .is_some_and(|at| st.mtime_ns as i128 + granularity as i128 <= at as i128)
}
/// A content hash taken like [`ExtractionCache::file_hash`] without touching
/// the cache, so workers can hash in parallel; [`ExtractionCache::apply_hash`]
/// records it.
pub struct HashProbe {
    result: Result<String>,
    update: Option<StatUpdate>,
    read_source: bool,
}
impl HashProbe {
    fn failed(error: crate::Error) -> Self {
        Self {
            result: Err(error),
            update: None,
            read_source: false,
        }
    }
    pub fn hash(&self) -> Option<&str> {
        self.result.as_deref().ok()
    }
}
/// The stat-index entry a freshly computed hash refreshes.
struct StatUpdate {
    key: String,
    salt: String,
    stat: Stat,
    at: i64,
}
/// Resolutions shared by the probes of one batch: the root and each source
/// directory resolve once instead of once per file (every component of a
/// resolved path costs an `lstat`). Resolving a directory and then the file
/// name from it walks the same components as resolving the whole path.
#[derive(Default)]
pub struct HashMemo {
    shared: bool,
    granularity: Option<i64>,
    root: std::sync::OnceLock<PathBuf>,
    dirs: std::sync::RwLock<std::collections::HashMap<PathBuf, PathBuf>>,
}
impl HashMemo {
    pub fn shared(granularity: i64) -> Self {
        Self {
            shared: true,
            granularity: Some(granularity),
            ..Self::default()
        }
    }
    fn granularity(&self, cache: &ExtractionCache) -> i64 {
        self.granularity.unwrap_or_else(|| cache.granularity())
    }
    fn resolve_root(&self, root: &Path) -> Result<PathBuf> {
        if !self.shared {
            return resolve(root);
        }
        if let Some(r) = self.root.get() {
            return Ok(r.clone());
        }
        let r = resolve(root)?;
        Ok(self.root.get_or_init(|| r).clone())
    }
    fn resolve_file(&self, p: &Path) -> Result<PathBuf> {
        let (Some(parent), Some(name)) = (p.parent(), p.file_name()) else {
            return resolve(p);
        };
        if !self.shared || !p.is_absolute() {
            return resolve(p);
        }
        let known = self
            .dirs
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(parent)
            .cloned();
        let dir = match known {
            Some(dir) => dir,
            None => {
                let dir = resolve(parent)?;
                self.dirs
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(parent.to_path_buf(), dir.clone());
                dir
            }
        };
        crate::fsutil::resolve_missing_from(&dir, Path::new(name)).map_err(crate::Error::from)
    }
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Prompt {
    Text(String),
    File(PathBuf),
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct CacheOptions {
    pub root: PathBuf,
    pub kind: String,
    pub cache_root: Option<PathBuf>,
    pub prompt: Option<Prompt>,
    pub prompt_file: Option<PathBuf>,
    pub allow_legacy: bool,
    pub allow_partial: bool,
    /// Extra key material (`load_cached`/`save_cached` `salt`): the entry key
    /// becomes [`salted_key`] of the content hash and this.
    pub salt: Option<String>,
}
impl Default for CacheOptions {
    fn default() -> Self {
        Self {
            root: PathBuf::from("."),
            kind: "ast".into(),
            cache_root: None,
            prompt: None,
            prompt_file: None,
            allow_legacy: true,
            allow_partial: false,
            salt: None,
        }
    }
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ExtractionCache {
    pub output: String,
    pub extractor_version: String,
    pub schema: i64,
    pub cleaned_ast_dirs: HashSet<String>,
    pub legacy_semantic_hits: usize,
    pub corrupt_cache_entries: usize,
    pub prompt_fp_cache: Map<String, Value>,
    pub stat_index: Map<String, Value>,
    pub stat_index_root: Option<PathBuf>,
    pub stat_index_anchor: Option<PathBuf>,
    pub stat_index_dirty: bool,
    /// The on-disk index file of the bound root, captured at bind time so a
    /// root switch flushes the outgoing root to its own file (#3989).
    pub stat_index_path: Option<PathBuf>,
    pub warnings: Vec<String>,
    pub source_reads: usize,
    pub computed_word_counts: usize,
    /// A supplied clock/granularity is useful for embedded deterministic callers.
    pub now_ns: Option<i64>,
    pub granularity_ns: Option<i64>,
    /// The grammar fingerprint of the AST directory; `None` is this build's
    /// [`grammar_fingerprint`] (a comparison may supply the reference's).
    pub grammar_fingerprint: Option<String>,
}
impl Default for ExtractionCache {
    fn default() -> Self {
        Self {
            output: paths::OUT_DIR.to_string(),
            extractor_version: format!(
                "{}-graphicle.{}",
                crate::UPSTREAM_VERSION,
                env!("CARGO_PKG_VERSION")
            ),
            schema: AST_CACHE_SCHEMA,
            cleaned_ast_dirs: HashSet::new(),
            legacy_semantic_hits: 0,
            corrupt_cache_entries: 0,
            prompt_fp_cache: Map::new(),
            stat_index: Map::new(),
            stat_index_root: None,
            stat_index_anchor: None,
            stat_index_dirty: false,
            stat_index_path: None,
            warnings: vec![],
            source_reads: 0,
            computed_word_counts: 0,
            now_ns: None,
            granularity_ns: None,
            grammar_fingerprint: None,
        }
    }
}
impl ExtractionCache {
    /// `v{version}-s{schema}-g{grammars}`: the versioned AST directory name.
    pub fn ast_version(&self) -> String {
        format!(
            "v{}-s{}-g{}",
            self.extractor_version,
            self.schema,
            self.grammar_fingerprint
                .as_deref()
                .unwrap_or_else(|| grammar_fingerprint())
        )
    }
    pub fn now(&self) -> i64 {
        self.now_ns.unwrap_or_else(clock_ns)
    }
    pub fn granularity(&self) -> i64 {
        self.granularity_ns.unwrap_or_else(|| {
            mtime_granularity(
                std::env::var("GRAPHICLE_MTIME_GRANULARITY_MS")
                    .ok()
                    .as_deref(),
            )
        })
    }
    pub fn base(&self, root: &Path) -> Result<PathBuf> {
        let out = Path::new(&self.output);
        let base = if out.is_absolute() {
            out.into()
        } else {
            resolve(root)?.join(out)
        };
        // The output folder can come with the repository: a cache there that
        // is, or lies below, a link to another machine is not used
        // (GHSA-g6c9-j4vm-mwq4). A folder the user configured on a share
        // stays usable; the check is remembered per thread.
        if !crate::fsutil::may_use_output(&base.join("cache")) {
            return Err(refused_cache(&base));
        }
        Ok(base)
    }
    pub fn stat_file(&self, root: &Path) -> Result<PathBuf> {
        Ok(self.base(root)?.join("cache/stat-index.json"))
    }
    pub fn cleanup_stale(&mut self, base: &Path, current: &Path) {
        // Not through a link (one a repository shipped as the versions'
        // folder, or as the cache folder above it): its entries are no stale
        // versions of this cache.
        if !self.cleaned_ast_dirs.insert(ps(current))
            || !real_folder(base)
            || !base.parent().is_some_and(real_folder)
        {
            return;
        }
        let Ok(children) = fs::read_dir(base) else {
            return;
        };
        for child in children.flatten() {
            let p = child.path();
            if p == current {
                continue;
            }
            // The entry's own type: a link (to another machine, say) is
            // neither followed nor removed as a folder (GHSA-g6c9-j4vm-mwq4).
            let Ok(kind) = child.file_type() else {
                continue;
            };
            if kind.is_dir() && child.file_name().to_string_lossy().starts_with('v') {
                let _ = fs::remove_dir_all(p);
            } else if !kind.is_dir() && p.extension().is_some_and(|s| s == "json") {
                let _ = fs::remove_file(p);
            }
        }
    }
    pub fn cache_dir(&mut self, root: &Path, kind: &str, fp: Option<&str>) -> Result<PathBuf> {
        let mut d = self.base(root)?.join("cache").join(kind);
        if kind == "ast" {
            let base = d;
            d = base.join(self.ast_version());
            if !crate::fsutil::may_use_output(&d) {
                return Err(refused_cache(&d));
            }
            self.cleanup_stale(&base, &d);
        } else if let Some(fp) = fp.filter(|s| !s.is_empty()) {
            d = d.join(format!("p{fp}"));
        }
        if !crate::fsutil::may_use_output(&d) {
            return Err(refused_cache(&d));
        }
        if d.exists() && !real_folder(&d) {
            return Err(crate::Error::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("{} is a link or a file, not a cache folder", ps(&d)),
            )));
        }
        fs::create_dir_all(&d).map_err(crate::Error::from)?;
        Ok(d)
    }
    /// Where the parser-derived facts of files cached for plain AST `options`
    /// are kept (`cache/syntax/v…-s…/<entry hash>.json`, keyed like the AST
    /// entries and versioned with them), so a run that reads a record from
    /// the cache does not parse the file for its cross-file passes either.
    /// Stale versions are cleared once; the directory is created on write.
    pub fn syntax_dir(&mut self, options: &CacheOptions) -> Option<PathBuf> {
        if !Self::plain_ast(options) {
            return None;
        }
        let location = options.cache_root.as_deref().unwrap_or(&options.root);
        let base = self.base(location).ok()?.join("cache").join("syntax");
        let d = base.join(self.ast_version());
        // Not a folder through a link to another machine (see `base`).
        if !crate::fsutil::may_use_output(&d) || (d.exists() && !real_folder(&d)) {
            return None;
        }
        self.cleanup_stale(&base, &d);
        Some(d)
    }
    pub fn resolve_prompt(
        &mut self,
        prompt: Option<&Prompt>,
        file: Option<&Path>,
    ) -> Option<String> {
        let prompt = file
            .map(|p| Prompt::File(p.into()))
            .or_else(|| prompt.cloned())?;
        let memo_key = file.and_then(|p| {
            Stat::read(p)
                .ok()
                .map(|st| json!([ps(p), st.size, st.mtime_ns]).to_string())
        });
        if let Some(key) = &memo_key
            && let Some(v) = self.prompt_fp_cache.get(key).and_then(Value::as_str)
        {
            return Some(v.into());
        }
        let content = match &prompt {
            Prompt::Text(s) => Ok(s.clone()),
            Prompt::File(p) => crate::fsutil::read_local_bounded(p, 4 << 20)
                .map(|b| String::from_utf8_lossy(&b).into_owned()),
        };
        match content {
            Ok(s) => {
                let fp = prompt_fingerprint(&s);
                if let Some(k) = memo_key {
                    self.prompt_fp_cache.insert(k, json!(fp));
                }
                Some(fp)
            }
            Err(e) => {
                let p = match prompt {
                    Prompt::Text(s) => s,
                    Prompt::File(p) => ps(&p),
                };
                self.warnings.push(format!("could not read extraction prompt {} ({}); semantic cache entries cannot be attributed to a prompt version and fall back to the unversioned layout, so this run may replay entries from an older extraction prompt (#1939).",python_compat::repr(&json!(p)),crate::io_compat::read_error(&e,Path::new(&p))));
                None
            }
        }
    }
    pub fn ensure_index(&mut self, root: &Path, cache_root: Option<&Path>) -> Result<()> {
        let new_root = resolve(cache_root.unwrap_or(root))?;
        if let Some(current) = self.stat_index_root.clone() {
            // `Path ==` in pathlib: on Windows `file_hash` binds the
            // normcased root, which names the same folder.
            if crate::fsutil::path_key(&current) == crate::fsutil::path_key(&new_root) {
                return Ok(());
            }
            // A later call naming a different cache root rebinds (#3989): the
            // outgoing root's pending entries go to its own file first, so no
            // root's stat-index.json ever holds another project's paths.
            self.warnings.push(format!(
                "stat index switched from cache root {} to {} within one process; each root's stat-index.json now only reflects its own files, but library callers crossing project roots in one process should still use a fresh process per root to avoid losing the fastpath (#3989).",
                python_compat::repr(&json!(ps(&current))),
                python_compat::repr(&json!(ps(&new_root)))
            ));
            self.flush();
        }
        let anchor = resolve(root)?;
        let p = self.stat_file(&new_root)?;
        self.stat_index_root = Some(new_root);
        self.stat_index_anchor = Some(anchor.clone());
        self.stat_index_path = Some(p.clone());
        self.stat_index.clear();
        if let Ok(s) = read_entry(&p)
            && let Ok(Value::Object(raw)) = serde_json::from_str(&s)
        {
            for (k, v) in raw {
                // A shipped index may name a file on another machine, which
                // a later flush would look at: such a key is dropped.
                if crate::fsutil::is_unc_like(Path::new(&k)) {
                    continue;
                }
                if Path::new(&k).is_absolute() {
                    self.stat_index.entry(k).or_insert(v);
                } else {
                    self.stat_index.insert(stat_absolute(&k, &anchor), v);
                }
            }
        }
        self.stat_index_dirty = false;
        Ok(())
    }
    pub fn flush(&mut self) {
        if !self.stat_index_dirty {
            return;
        }
        let Some(root) = self.stat_index_root.as_ref() else {
            return;
        };
        if !root.is_dir() {
            self.stat_index_dirty = false;
            return;
        }
        let Some(path) = self
            .stat_index_path
            .clone()
            .or_else(|| self.stat_file(root).ok())
        else {
            self.stat_index_dirty = false;
            return;
        };
        // The cache folder may have become a link to another machine since
        // the index was bound (a pull during `watch` or `serve`).
        if !path.parent().is_some_and(crate::fsutil::may_use_output) {
            self.stat_index_dirty = false;
            return;
        }
        let mut on_disk = Map::new();
        for (k, v) in &self.stat_index {
            if crate::fsutil::may_follow(Path::new(k)) && Path::new(k).exists() {
                let key = self
                    .stat_index_anchor
                    .as_ref()
                    .map(|a| stat_relative(k, a))
                    .unwrap_or(k.clone());
                on_disk.insert(key, v.clone());
            }
        }
        let result = (|| -> Result<()> {
            fs::create_dir_all(path.parent().unwrap()).map_err(crate::Error::from)?;
            let mut data = serde_json::to_vec(&on_disk).map_err(crate::Error::from)?; // The disk layout uses ASCII escaping like json.dumps.
            if data.iter().any(|b| *b >= 128) {
                data = compact_ascii(&Value::Object(on_disk))?;
            }
            atomic_write(&path, &data, "stat-index.")
        })();
        let _ = result;
        self.stat_index_dirty = false;
    }
    pub fn stat_entry(&mut self, key: &str, st: Stat, at: i64) -> &mut Value {
        let e = self
            .stat_index
            .entry(key.to_string())
            .or_insert(Value::Null);
        if !e.is_object() || e["size"] != json!(st.size) || e["mtime_ns"] != json!(st.mtime_ns) {
            *e = json!({"size":st.size,"mtime_ns":st.mtime_ns});
        }
        e["indexed_at_ns"] = json!(at);
        e
    }
    pub fn file_hash(
        &mut self,
        path: &Path,
        root: &Path,
        cache_root: Option<&Path>,
    ) -> Result<String> {
        self.file_hash_with(path, root, cache_root, false)
    }
    /// [`Self::file_hash`]; `include_frontmatter` keeps a Markdown file's
    /// YAML frontmatter in the hash, as the AST cache needs since it affects
    /// page facts (Graphify 0.9.122, #5480).
    pub fn file_hash_with(
        &mut self,
        path: &Path,
        root: &Path,
        cache_root: Option<&Path>,
        include_frontmatter: bool,
    ) -> Result<String> {
        let p = normalize(path);
        let root = normalize(root);
        if !local_file(&p, &crate::fsutil::share_home(&root)) {
            return Err(format!("file_hash requires a file, got: {}", ps(&p)).into());
        }
        self.ensure_index(&root, cache_root)?;
        let probe = self.probe_hash(&p, &root, &HashMemo::default(), include_frontmatter);
        self.apply_hash(probe)
    }
    /// [`Self::file_hash`] for many files: the stats, reads and SHA-256 run on
    /// up to `workers` threads, then the stat-index updates are applied in
    /// `paths` order, so the index holds what hashing the files one by one
    /// would leave (up to the observation timestamps).
    pub fn file_hashes(
        &mut self,
        paths: &[&Path],
        root: &Path,
        cache_root: Option<&Path>,
        workers: usize,
    ) -> Vec<Result<String>> {
        self.file_hashes_with(paths, root, cache_root, workers, false)
    }
    /// [`Self::file_hashes`] with [`Self::file_hash_with`]'s
    /// `include_frontmatter`.
    pub fn file_hashes_with(
        &mut self,
        paths: &[&Path],
        root: &Path,
        cache_root: Option<&Path>,
        workers: usize,
        include_frontmatter: bool,
    ) -> Vec<Result<String>> {
        let mut out = Vec::with_capacity(paths.len());
        // One by one until a file has loaded the index, so the first
        // `ensure_index` sees exactly what sequential hashing would.
        let mut next = 0;
        while next < paths.len() && self.stat_index_root.is_none() {
            out.push(self.file_hash_with(paths[next], root, cache_root, include_frontmatter));
            next += 1;
        }
        let root = normalize(root);
        let home = crate::fsutil::share_home(&root);
        let memo = HashMemo::shared(self.granularity());
        let this = &*self;
        let probes = crate::par::map(&paths[next..], workers, |path| {
            let p = normalize(path);
            if !local_file(&p, &home) {
                return HashProbe::failed(
                    format!("file_hash requires a file, got: {}", ps(&p)).into(),
                );
            }
            this.probe_hash(&p, &root, &memo, include_frontmatter)
        });
        out.extend(probes.into_iter().map(|probe| self.apply_hash(probe)));
        out
    }
    /// The read-only part of [`Self::file_hash`] (after its file check and
    /// index load): the digest, plus the stat-index change it implies, which
    /// [`Self::apply_hash`] records.
    pub fn probe_hash(
        &self,
        p: &Path,
        root: &Path,
        memo: &HashMemo,
        include_frontmatter: bool,
    ) -> HashProbe {
        let probe = || -> Result<HashProbe> {
            let resolved = memo.resolve_file(p)?;
            let abs_key = ps(&resolved);
            let resolved_root = memo.resolve_root(root)?;
            let salt = if let Ok(rel) = resolved.strip_prefix(&resolved_root) {
                let walked = absolute(p)?;
                let walked_root = absolute(root)?;
                let rel = if let Ok(r) = walked.strip_prefix(&walked_root) {
                    r.into()
                } else {
                    walked
                        .ancestors()
                        .skip(1)
                        .find(|parent| resolve(parent).is_ok_and(|p| p == resolved_root))
                        .and_then(|parent| walked.strip_prefix(parent).ok())
                        .unwrap_or(rel)
                        .to_path_buf()
                };
                ps(&rel).replace(std::path::MAIN_SEPARATOR, "/")
            } else {
                abs_key.replace(std::path::MAIN_SEPARATOR, "/")
            };
            // The salt keeps the path's case: case sensitivity belongs to
            // the volume, not the platform (Graphify 0.9.101, #4925).
            let markdown = p
                .extension()
                .is_some_and(|s| s.to_string_lossy().to_lowercase() == "md");
            // The two Markdown modes keep separate stat-index slots.
            let slot = if markdown && include_frontmatter {
                format!("ast-md\0{salt}")
            } else {
                salt.clone()
            };
            let st = Stat::read(p).ok();
            if let Some(st) = st
                && let Some(entry) = self.stat_index.get(&abs_key)
                && stat_fresh(entry, st, memo.granularity(self))
                && let Some(hash) = entry
                    .get("hashes")
                    .and_then(|v| v.get(&slot))
                    .and_then(Value::as_str)
                    // The digest becomes the name of the entry's file, and the
                    // index can come with the repository: anything else than a
                    // digest is hashed again.
                    .filter(|hash| is_digest(hash))
            {
                return Ok(HashProbe {
                    result: Ok(hash.into()),
                    update: None,
                    read_source: false,
                });
            }
            let at = self.now();
            let raw = read_cache_source_bounded(p)?;
            let content = if markdown && !include_frontmatter {
                body_content(&raw)
            } else {
                raw
            };
            let mut h = Sha256::new();
            h.update(content);
            h.update([0]);
            h.update(salt.as_bytes());
            let digest = format!("{:x}", h.finalize());
            Ok(HashProbe {
                result: Ok(digest),
                update: st.map(|stat| StatUpdate {
                    key: abs_key,
                    salt: slot,
                    stat,
                    at,
                }),
                read_source: true,
            })
        };
        probe().unwrap_or_else(HashProbe::failed)
    }
    /// Record a [`HashProbe`] in the stat index and counters; yields its digest.
    pub fn apply_hash(&mut self, probe: HashProbe) -> Result<String> {
        if probe.read_source {
            self.source_reads += 1;
        }
        let digest = probe.result?;
        if let Some(u) = probe.update {
            let entry = self.stat_entry(&u.key, u.stat, u.at);
            if !entry["hashes"].is_object() {
                entry["hashes"] = json!({});
            }
            entry["hashes"][u.salt] = json!(digest);
            entry.as_object_mut().unwrap().shift_remove("hash");
            self.stat_index_dirty = true;
        }
        Ok(digest)
    }
    pub fn cached_word_count(
        &mut self,
        path: &Path,
        root: &Path,
        compute: impl FnOnce(&Path) -> Result<Value>,
        cache_root: Option<&Path>,
    ) -> Result<Value> {
        let lookup = self.word_count_lookup(path, root, cache_root)?;
        match lookup {
            WordCountLookup::Hit { value } => Ok(value),
            WordCountLookup::Missing { ticket } => {
                let n = compute(path)?;
                self.complete_word_count(ticket, n)
            }
        }
    }
    pub fn word_count_lookup(
        &mut self,
        path: &Path,
        root: &Path,
        cache_root: Option<&Path>,
    ) -> Result<WordCountLookup> {
        let p = normalize(path);
        let root = normalize(root);
        self.ensure_index(&root, cache_root)?;
        let key = ps(&resolve(&p)?);
        let st = Stat::read(&p).ok();
        if let Some(st) = st
            && let Some(e) = self.stat_index.get(&key)
            && stat_fresh(e, st, self.granularity())
            && let Some(n) = e.get("word_count")
        {
            return Ok(WordCountLookup::Hit { value: n.clone() });
        }
        Ok(WordCountLookup::Missing {
            ticket: WordCountTicket {
                key,
                st,
                observed_at_ns: self.now(),
            },
        })
    }
    pub fn complete_word_count(&mut self, ticket: WordCountTicket, n: Value) -> Result<Value> {
        self.computed_word_counts += 1;
        if let Some(st) = ticket.st {
            self.stat_entry(&ticket.key, st, ticket.observed_at_ns)["word_count"] = n.clone();
            self.stat_index_dirty = true;
        }
        Ok(n)
    }
    /// [`Self::cached_word_count`] for many files: lookups and counting run on
    /// up to `workers` threads, then the index updates are applied in `paths`
    /// order, stopping at (and returning) the first failed lookup, as a
    /// sequential loop would.
    pub fn cached_word_counts(
        &mut self,
        paths: &[&Path],
        root: &Path,
        cache_root: Option<&Path>,
        workers: usize,
        compute: impl Fn(&Path) -> Value + Sync,
    ) -> Result<Vec<Value>> {
        if paths.is_empty() {
            return Ok(vec![]);
        }
        self.ensure_index(&normalize(root), cache_root)?;
        let memo = HashMemo::shared(self.granularity());
        let this = &*self;
        let looked = crate::par::map(paths, workers, |path| -> Result<WordCount> {
            let p = normalize(path);
            let key = ps(&memo.resolve_file(&p)?);
            let st = Stat::read(&p).ok();
            if let Some(st) = st
                && let Some(e) = this.stat_index.get(&key)
                && stat_fresh(e, st, memo.granularity(this))
                && let Some(n) = e.get("word_count")
            {
                return Ok(WordCount::Hit(n.clone()));
            }
            let ticket = WordCountTicket {
                key,
                st,
                observed_at_ns: this.now(),
            };
            Ok(WordCount::Counted(ticket, compute(path)))
        });
        let mut out = Vec::with_capacity(paths.len());
        for looked in looked {
            out.push(match looked? {
                WordCount::Hit(n) => n,
                WordCount::Counted(ticket, n) => self.complete_word_count(ticket, n)?,
            });
        }
        Ok(out)
    }
    pub fn load(&mut self, path: &Path, options: &CacheOptions) -> Result<Option<Value>> {
        let Some(location) = self.locate(path, options)? else {
            return Ok(None);
        };
        let parsed = Self::parse_located(&location, path, options)?;
        Ok(self.record_located(&location, parsed))
    }
    /// Where the cache entry for `path` lives, if one exists. This is the
    /// part of [`Self::load`] that touches cache state (content hash index,
    /// prompt fingerprint, directory layout); reading the entry itself is the
    /// pure [`Self::parse_located`], so many entries can be parsed in parallel
    /// after locating them one by one.
    pub fn locate(
        &mut self,
        path: &Path,
        options: &CacheOptions,
    ) -> Result<Option<CacheEntryLocation>> {
        let Ok(hash) = self.file_hash_with(
            path,
            &options.root,
            options.cache_root.as_deref(),
            options.kind == "ast",
        ) else {
            return Ok(None);
        };
        let hash = salted_key(&hash, options.salt.as_deref());
        let fp = self.resolve_prompt(options.prompt.as_ref(), options.prompt_file.as_deref());
        let location = options.cache_root.as_deref().unwrap_or(&options.root);
        let mut entry = entry_path(
            &self.cache_dir(location, &options.kind, fp.as_deref())?,
            &options.kind,
            &hash,
            false,
        );
        let mut legacy = false;
        if fp.is_some() && !regular_entry(&entry) && options.allow_legacy {
            let p = entry_path(
                &self.cache_dir(location, &options.kind, None)?,
                &options.kind,
                &hash,
                false,
            );
            if regular_entry(&p) {
                entry = p;
                legacy = true;
            }
        }
        if !regular_entry(&entry) {
            return Ok(None);
        }
        Ok(Some(CacheEntryLocation { entry, legacy }))
    }
    /// Read and validate a located entry without touching cache state.
    pub fn parse_located(
        location: &CacheEntryLocation,
        path: &Path,
        options: &CacheOptions,
    ) -> Result<LocatedEntry> {
        let data = match read_entry(&location.entry) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return Err(e.into()),
            Err(_) => return Ok(LocatedEntry::Miss),
        };
        let mut result: Value = match serde_json::from_str(&data) {
            Ok(d) => d,
            Err(_) => return Ok(LocatedEntry::Corrupt),
        };
        drop(data);
        if !options.allow_partial && result.is_object() {
            if truth(&result["partial"]) {
                return Ok(LocatedEntry::Miss);
            }
            if options.kind.starts_with("semantic")
                && !truth(&result["nodes"])
                && !truth(&result["hyperedges"])
            {
                return Ok(LocatedEntry::Miss);
            }
        }
        if options.kind.starts_with("semantic")
            && result.is_object()
            && !semantic_matches(&result, path, &options.root)?
        {
            return Ok(LocatedEntry::Miss);
        }
        if result.is_object() {
            // A source under a walked directory alias can carry ROOT_MARKER
            // too. Restore it before treating ordinary relative paths as such.
            restore_entry_paths(&mut result, path, &options.root);
            // An entry can come with the repository (a shipped output
            // folder): a path in it on another machine is blanked as a fresh
            // extraction's is (GHSA-g6c9-j4vm-mwq4).
            result = crate::extract::strip_remote_paths(result);
            crate::stored_paths::drop_remote_sources(
                &mut result,
                &crate::stored_paths::Home::of(&options.root),
            );
            // A recorded target file that is gone makes the replayed edges
            // name a path the run cannot remap: re-extract instead (#4185).
            let targets = result
                .as_object_mut()
                .and_then(|m| m.shift_remove(CACHED_TARGETS_KEY));
            let home = crate::fsutil::share_home(&options.root);
            if let Some(Value::Array(targets)) = targets
                && !targets.iter().filter_map(Value::as_str).all(|t| {
                    // A stored target on another machine counts as gone, in
                    // a scan or not (a shipped entry; GHSA-g6c9-j4vm-mwq4).
                    let path = target_file_path(t, &options.root);
                    !crate::fsutil::leaves_share(home.as_deref(), &path)
                        && crate::inputs::is_file(&path)
                })
            {
                return Ok(LocatedEntry::Miss);
            }
        }
        Ok(LocatedEntry::Hit(result))
    }
    /// Account a parsed entry in this cache's counters and yield the hit.
    pub fn record_located(
        &mut self,
        location: &CacheEntryLocation,
        parsed: LocatedEntry,
    ) -> Option<Value> {
        match parsed {
            LocatedEntry::Hit(value) => {
                if location.legacy {
                    self.legacy_semantic_hits += 1;
                }
                Some(value)
            }
            LocatedEntry::Corrupt => {
                self.corrupt_cache_entries += 1;
                None
            }
            LocatedEntry::Miss => None,
        }
    }
    /// Remove only the current content's entries in this prompt/mode namespace.
    /// Rejected extraction results must not become permanent cache hits on retry.
    pub fn invalidate(&mut self, path: &Path, options: &CacheOptions) -> Result<()> {
        let hash = self.file_hash(path, &options.root, options.cache_root.as_deref())?;
        let fp = self.resolve_prompt(options.prompt.as_ref(), options.prompt_file.as_deref());
        let location = options.cache_root.as_deref().unwrap_or(&options.root);
        let mut directories = vec![self.cache_dir(location, &options.kind, fp.as_deref())?];
        if fp.is_some() && options.allow_legacy {
            directories.push(self.cache_dir(location, &options.kind, None)?);
        }
        for directory in directories {
            // A semantic entry may be in its hash shard or, older, flat.
            let mut entries = vec![directory.join(format!("{hash}.json"))];
            if options.kind.starts_with("semantic") {
                entries.push(entry_path(&directory, &options.kind, &hash, true));
            }
            for entry in entries {
                match fs::remove_file(entry) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(())
    }

    pub fn save(&mut self, path: &Path, result: &Value, options: &CacheOptions) -> Result<()> {
        if !path.is_file() {
            return Ok(());
        }
        let bytes = Self::encode_entry(path, result, options)?;
        self.save_encoded(path, &bytes, options, None)
    }
    /// The on-disk bytes [`Self::save`] writes for `result`: the per-file
    /// record with sources and ids made relative to the root. Pure, so
    /// extraction workers can encode their own records.
    pub fn encode_entry(path: &Path, result: &Value, options: &CacheOptions) -> Result<Vec<u8>> {
        let mut on_disk = result.clone();
        if on_disk.is_object() {
            if options.kind == "ast" {
                let targets = present_target_files(&on_disk, &options.root);
                if !targets.is_empty() {
                    on_disk[CACHED_TARGETS_KEY] = json!(targets);
                }
            }
            relativize_sources(&mut on_disk, &options.root);
            relativize_ids(&mut on_disk, path, &options.root);
        }
        let mut bytes = vec![];
        python_json::write(&mut bytes, &on_disk, None, true).map_err(crate::Error::from)?;
        Ok(bytes)
    }
    /// Write bytes from [`Self::encode_entry`] as the entry for `path`.
    pub fn save_encoded(
        &mut self,
        path: &Path,
        bytes: &[u8],
        options: &CacheOptions,
        syntax: Option<&[u8]>,
    ) -> Result<()> {
        if !path.is_file() {
            return Ok(());
        }
        let hash = salted_key(
            &self.file_hash_with(
                path,
                &options.root,
                options.cache_root.as_deref(),
                options.kind == "ast",
            )?,
            options.salt.as_deref(),
        );
        let fp = self.resolve_prompt(options.prompt.as_ref(), options.prompt_file.as_deref());
        let dir = self.cache_dir(
            options.cache_root.as_deref().unwrap_or(&options.root),
            &options.kind,
            fp.as_deref(),
        )?;
        let entry = entry_path(&dir, &options.kind, &hash, true);
        // The entry's folder is made for every kind, not only the semantic
        // shards (Graphify 0.9.131, #6097). The write itself is whole
        // (`write_all`) and the temporary file is closed once by its owner,
        // so upstream's short-write and double-close faults have no
        // counterpart here.
        if let Some(parent) = entry.parent() {
            if !crate::fsutil::may_use_output(parent) || (parent.exists() && !real_folder(parent)) {
                return Err(refused_cache(parent));
            }
            if !real_folder(parent) {
                fs::create_dir_all(parent).map_err(crate::Error::from)?;
            }
        }
        atomic_write(&entry, bytes, &format!("{hash}."))?;
        if let Some(syntax) = syntax
            && let Some(dir) = self.syntax_dir(options)
        {
            write_syntax(&dir, &hash, syntax);
        }
        Ok(())
    }
    /// Whether AST entries for `options` can be located and saved without the
    /// prompt/legacy handling: no prompt, so the entry directory is the one
    /// versioned AST directory.
    fn plain_ast(options: &CacheOptions) -> bool {
        options.kind == "ast" && options.prompt.is_none() && options.prompt_file.is_none()
    }
    /// The AST entry directory [`Self::save_encoded`] would write to, once
    /// this cache has loaded its stat index and run [`Self::cache_dir`] for
    /// it (which clears stale versions once per cache). Until then, `None`:
    /// saving must go through [`Self::save_encoded`].
    pub fn shared_ast_dir(&self, options: &CacheOptions) -> Option<PathBuf> {
        if !Self::plain_ast(options) || self.stat_index_root.is_none() {
            return None;
        }
        let location = options.cache_root.as_deref().unwrap_or(&options.root);
        let dir = self
            .base(location)
            .ok()?
            .join("cache")
            .join("ast")
            .join(self.ast_version());
        self.cleaned_ast_dirs.contains(&ps(&dir)).then_some(dir)
    }
    /// [`Self::save_encoded`] from a worker thread, for a `dir` from
    /// [`Self::shared_ast_dir`]: the same file check, hash, directory and
    /// bytes. The stat-index change the hash implies comes back as a probe
    /// for [`Self::apply_hash`] (applied even when the write fails, as the
    /// sequential save records the hash before writing).
    pub fn save_encoded_shared(
        &self,
        path: &Path,
        bytes: &[u8],
        options: &CacheOptions,
        dir: &Path,
        memo: &HashMemo,
        syntax: Option<(&Path, &[u8])>,
    ) -> (Option<HashProbe>, Result<()>) {
        if !path.is_file() {
            return (None, Ok(()));
        }
        let p = normalize(path);
        if !p.is_file() {
            return (
                None,
                Err(format!("file_hash requires a file, got: {}", ps(&p)).into()),
            );
        }
        let mut probe = self.probe_hash(&p, &normalize(&options.root), memo, options.kind == "ast");
        let hash = match std::mem::replace(&mut probe.result, Ok(String::new())) {
            Ok(hash) => {
                probe.result = Ok(hash.clone());
                salted_key(&hash, options.salt.as_deref())
            }
            Err(e) => return (None, Err(e)),
        };
        let dir_ready = if real_folder(dir) {
            Ok(())
        } else {
            fs::create_dir_all(dir).map_err(crate::Error::from)
        };
        let written = dir_ready.and_then(|()| {
            atomic_write(
                &dir.join(format!("{hash}.json")),
                bytes,
                &format!("{hash}."),
            )
        });
        if written.is_ok()
            && let Some((syntax_dir, syntax)) = syntax
        {
            write_syntax(syntax_dir, &hash, syntax);
        }
        (Some(probe), written)
    }
    /// [`Self::load`] for many AST entries with `post` applied to each hit:
    /// the hashing and entry reads run on up to `workers` threads, and the
    /// stat-index updates and counters are applied in `paths` order, as a
    /// sequential loop would. `Ok(None)` is a miss.
    pub fn load_many(
        &mut self,
        paths: &[&Path],
        options: &CacheOptions,
        workers: usize,
        post: impl Fn(&Path, &Path, &mut Value) + Sync,
    ) -> Vec<Result<Option<Value>>> {
        self.load_many_salted(paths, options, workers, |_| options.salt.clone(), post)
    }
    /// [`Self::load_many`] with each path's own key `salt` (`cache_salt`),
    /// computed on the calling thread.
    pub fn load_many_salted(
        &mut self,
        paths: &[&Path],
        options: &CacheOptions,
        workers: usize,
        salt: impl Fn(&Path) -> Option<String>,
        post: impl Fn(&Path, &Path, &mut Value) + Sync,
    ) -> Vec<Result<Option<Value>>> {
        let salts = paths.iter().map(|p| salt(p)).collect::<Vec<_>>();
        if !Self::plain_ast(options) {
            // Prompted or semantic entries: locate one by one (prompt
            // fingerprints, legacy layout), then parse in parallel.
            let located = paths
                .iter()
                .zip(&salts)
                .map(|(p, salt)| {
                    let options = CacheOptions {
                        salt: salt.clone(),
                        ..options.clone()
                    };
                    self.locate(p, &options)
                })
                .collect::<Vec<_>>();
            let parsed = crate::par::map(
                &located.iter().zip(paths).collect::<Vec<_>>(),
                workers,
                |(location, path)| match location {
                    Ok(Some(location)) => Some(Self::parse_located(location, path, options).map(
                        |mut entry| {
                            if let LocatedEntry::Hit(value) = &mut entry {
                                post(path, &location.entry, value);
                            }
                            entry
                        },
                    )),
                    _ => None,
                },
            );
            return located
                .into_iter()
                .zip(parsed)
                .map(|(location, parsed)| match (location, parsed) {
                    (Ok(Some(location)), Some(parsed)) => {
                        parsed.map(|entry| self.record_located(&location, entry))
                    }
                    (Ok(_), _) => Ok(None),
                    (Err(e), _) => Err(e),
                })
                .collect();
        }
        let hashes = self.file_hashes_with(
            paths,
            &options.root,
            options.cache_root.as_deref(),
            workers,
            options.kind == "ast",
        );
        let location = options.cache_root.as_deref().unwrap_or(&options.root);
        // `locate` resolves the entry directory after each successful hash;
        // it is the same directory every time, created (and stale versions
        // cleared) by the first call.
        let dir = hashes
            .iter()
            .any(Result::is_ok)
            .then(|| self.cache_dir(location, &options.kind, None));
        let entries = hashes
            .into_iter()
            .zip(&salts)
            .map(|(hash, salt)| match (hash, &dir) {
                (Err(_), _) | (_, None) => Ok(None),
                (Ok(hash), Some(Ok(dir))) => Ok(Some(entry_path(
                    dir,
                    &options.kind,
                    &salted_key(&hash, salt.as_deref()),
                    false,
                ))),
                (Ok(_), Some(Err(e))) => Err(crate::Error::Internal(e.to_string())),
            })
            .collect::<Vec<_>>();
        let parsed = crate::par::map(
            &entries.iter().zip(paths).collect::<Vec<_>>(),
            workers,
            |(entry, path)| match entry {
                Ok(Some(entry)) if regular_entry(entry) => {
                    let location = CacheEntryLocation {
                        entry: entry.clone(),
                        legacy: false,
                    };
                    Some(
                        Self::parse_located(&location, path, options).map(|mut entry| {
                            if let LocatedEntry::Hit(value) = &mut entry {
                                post(path, &location.entry, value);
                            }
                            (location, entry)
                        }),
                    )
                }
                _ => None,
            },
        );
        entries
            .into_iter()
            .zip(parsed)
            .map(|(entry, parsed)| {
                entry?;
                match parsed {
                    Some(Ok((location, entry))) => Ok(self.record_located(&location, entry)),
                    Some(Err(e)) => Err(e),
                    None => Ok(None),
                }
            })
            .collect()
    }
    fn cache_entries(&self, root: &Path, kinds: &[&str], flat: bool) -> Result<Vec<PathBuf>> {
        let base = self.base(root)?.join("cache");
        let mut entries = vec![];
        // A cache folder a repository shipped as a link: the folders below
        // it would be listed (and cleared) where the link leads.
        if !real_folder(&base) {
            return Ok(entries);
        }
        if flat {
            json_files(&base, false, &mut entries)
        }
        for kind in kinds {
            json_files(&base.join(kind), true, &mut entries);
        }
        Ok(entries)
    }
    pub fn cached_files(&self, root: &Path) -> Result<BTreeSet<String>> {
        Ok(self
            .cache_entries(root, &["ast", "semantic", "semantic-deep"], true)?
            .iter()
            .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
            .collect())
    }
    pub fn clear(&self, root: &Path) -> Result<()> {
        for f in self.cache_entries(root, &["ast", "semantic", "semantic-deep"], true)? {
            fs::remove_file(f).map_err(crate::Error::from)?;
        }
        Ok(())
    }
    pub fn prune(&self, root: &Path, live: &HashSet<String>) -> Result<usize> {
        let mut pruned = 0;
        for p in self.cache_entries(root, &["semantic", "semantic-deep"], false)? {
            let stem = p.file_stem().unwrap_or_default().to_string_lossy();
            if !live.contains(stem.as_ref()) && fs::remove_file(p).is_ok() {
                pruned += 1
            }
        }
        Ok(pruned)
    }
    pub fn check_semantic(&mut self, files: &[String], options: &SemanticOptions) -> Result<Value> {
        let opt = options.cache_options();
        let mut nodes = vec![];
        let mut edges = vec![];
        let mut hyper = vec![];
        let mut uncached = vec![];
        let before = self.legacy_semantic_hits;
        let corrupt = self.corrupt_cache_entries;
        for f in files {
            let p = Path::new(f);
            let p = if p.is_absolute() {
                p.into()
            } else {
                options.root.join(p)
            };
            if let Some(result) = self.load(&p, &opt)? {
                nodes.extend_from_slice(ar(&result["nodes"]));
                edges.extend_from_slice(ar(&result["edges"]));
                hyper.extend_from_slice(ar(&result["hyperedges"]));
            } else {
                uncached.push(f.clone())
            }
        }
        let n = self.legacy_semantic_hits - before;
        if n > 0 {
            self.warnings.push(format!("{n} semantic cache entr{} predate extraction-prompt fingerprinting and were written by an unknown prompt version; they were replayed as-is, so this graph may mix extraction vintages. Re-run with --force (or GRAPHICLE_FORCE=1) to re-extract them with the current prompt (#1939).",if n==1{"y"}else{"ies"}));
        }
        let n = self.corrupt_cache_entries - corrupt;
        if n > 0 {
            self.warnings.push(format!("{n} semantic cache entr{} could not be parsed as JSON and were treated as misses, so those files were re-extracted. A corrupt entry stays on disk and fails again every run; run with --force (or GRAPHICLE_FORCE=1) to rewrite them, or clear the cache to stop paying for the re-extraction (#2405).",if n==1{"y"}else{"ies"}));
        }
        Ok(json!([nodes, edges, hyper, uncached]))
    }
    pub fn save_semantic(
        &mut self,
        nodes: &[Value],
        edges: &[Value],
        hyper: &[Value],
        options: &SemanticOptions,
    ) -> Result<usize> {
        let matcher = SourceMatcher::new(&options.root)?;
        let mut groups = Map::<String, Value>::new();
        let source_of = |item: &Value| {
            item.get("source_file")
                .filter(|s| truth(s))
                .and_then(Value::as_str)
                .map(|s| s.to_string())
        };
        // An edge without a source file is kept with the one file both its
        // endpoints belong to; conflicting node provenance is ambiguous
        // (Graphify 0.9.124, 5c8bfeeb).
        let mut owner_by_id: BTreeMap<String, Option<String>> = BTreeMap::new();
        if edges.iter().any(|e| source_of(e).is_none()) {
            for n in nodes {
                let Some(id) = n
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let owner = source_of(n).map(|s| matcher.normalized(&s));
                match owner_by_id.get(id) {
                    None => {
                        owner_by_id.insert(id.to_string(), owner);
                    }
                    Some(previous) if *previous != owner => {
                        owner_by_id.insert(id.to_string(), None);
                    }
                    Some(_) => {}
                }
            }
        }
        for (bucket, items) in [("nodes", nodes), ("edges", edges), ("hyperedges", hyper)] {
            for item in items {
                let src = match source_of(item) {
                    Some(src) => src,
                    None if bucket == "edges" => {
                        let owner = |key: &str| {
                            item.get(key)
                                .and_then(Value::as_str)
                                .and_then(|id| owner_by_id.get(id).cloned().flatten())
                        };
                        match (owner("source"), owner("target")) {
                            (Some(left), Some(right)) if left == right => left,
                            _ => continue,
                        }
                    }
                    None => continue,
                };
                let src = src.as_str();
                let norm = matcher.normalized(src);
                let mut item = item.clone();
                if norm != src || item.get("source_file").and_then(Value::as_str) != Some(src) {
                    item["source_file"] = json!(norm);
                }
                groups.entry(norm).or_insert_with(empty_group)[bucket]
                    .as_array_mut()
                    .unwrap()
                    .push(item);
            }
        }
        let allowed = options
            .allowed_source_files
            .as_ref()
            .map(|p| {
                p.iter()
                    .map(|p| matcher.identity(p))
                    .collect::<Result<BTreeSet<_>>>()
            })
            .transpose()?;
        let partial = options
            .partial_source_files
            .as_ref()
            .map(|p| {
                p.iter()
                    .map(|p| matcher.identity(p))
                    .collect::<Result<BTreeSet<_>>>()
            })
            .transpose()?;
        // A `source_file` a model wrote can name a path on another machine
        // or one through a link to it: not looked at (GHSA-g6c9-j4vm-mwq4).
        let home = crate::fsutil::share_home(&options.root);
        let is_file = |p: &Path| local_file(p, &home);
        let recover = |f: &str| -> Result<(PathBuf, PathBuf)> {
            let mut path = matcher.identity(f)?;
            // Not resolved either when it is off the project's share:
            // resolving looks at each part.
            let mut resolved = if crate::fsutil::leaves_share(home.as_deref(), &path) {
                path.clone()
            } else {
                resolve(&path).or_else(|_| absolute(&path))?
            };
            if !is_file(&resolved)
                && let Some(allowed) = &allowed
            {
                let matches = allowed
                    .iter()
                    .filter(|p| p.file_name() == path.file_name())
                    .collect::<Vec<_>>();
                if matches.len() == 1 {
                    path = matches[0].clone();
                    resolved = path.clone();
                }
            }
            let normalized = normalize(&path);
            Ok((normalized, resolved))
        };
        if let Some(partial) = &partial {
            let present = groups
                .keys()
                .map(|k| matcher.identity(k))
                .collect::<Result<BTreeSet<_>>>()?;
            for path in partial {
                if !present.contains(path) {
                    groups.entry(ps(path)).or_insert_with(empty_group);
                }
            }
        }
        let skipped = |f: &str| -> Result<bool> {
            let (path, resolved) = recover(f)?;
            Ok(!is_file(&resolved)
                || allowed
                    .as_ref()
                    .is_some_and(|allowed| !allowed.contains(&path)))
        };
        if allowed.is_some() {
            let mut dropped = BTreeSet::new();
            let mut written = BTreeSet::new();
            for (f, result) in &groups {
                let target = if skipped(f)? {
                    &mut dropped
                } else {
                    &mut written
                };
                for n in ar(&result["nodes"]) {
                    if !n["id"].is_null()
                        && let Some(k) = python_compat::scalar_key(&n["id"])
                    {
                        target.insert(k);
                    }
                }
            }
            dropped.retain(|id| !written.contains(id));
            if !dropped.is_empty() {
                for (f, result) in &mut groups {
                    if !skipped(f)? {
                        prune_dangling(result, &dropped);
                    }
                }
            }
        }
        let mut saved = 0;
        let mut not_file = 0;
        let group_count = groups.len();
        for (f, mut result) in groups {
            let (path, p) = recover(&f)?;
            if !is_file(&p) {
                not_file += 1;
                continue;
            }
            if path != matcher.identity(&f)? {
                let corrected = matcher.normalized(&ps(&path));
                for bucket in ["nodes", "edges", "hyperedges"] {
                    for item in result[bucket].as_array_mut().unwrap() {
                        item["source_file"] = json!(corrected);
                    }
                }
            }
            if allowed
                .as_ref()
                .is_some_and(|allowed| !allowed.contains(&path))
            {
                self.warnings.push(format!("semantic cache skipped out-of-scope source_file {}; the file was not dispatched for extraction",python_compat::repr(&json!(f))));
                continue;
            }
            let mut prev_partial = false;
            let mut opt = options.cache_options();
            if options.merge_existing {
                opt.allow_legacy = false;
                opt.allow_partial = true;
                if let Some(prev) = self.load(&path, &opt)?.filter(truth) {
                    prev_partial = truth(&prev["partial"]);
                    for bucket in ["nodes", "edges", "hyperedges"] {
                        let mut items = ar(&prev[bucket]).to_vec();
                        items.extend_from_slice(ar(&result[bucket]));
                        result[bucket] = json!(items);
                    }
                }
            }
            let partial = partial.as_ref().is_some_and(|p| p.contains(&path))
                || group_partial(&result)
                || prev_partial;
            if partial {
                result["partial"] = json!(true)
            }
            if !partial && !truth(&result["nodes"]) && !truth(&result["hyperedges"]) {
                continue;
            }
            self.save(&path, &result, &opt)?;
            saved += 1;
        }
        if not_file > 0 && not_file == group_count {
            self.warnings.push(format!("save_semantic_cache: all {not_file} source_file group(s) were skipped because their paths do not resolve to real files. This usually means ``root`` is anchored to the wrong directory (e.g. the --out directory instead of the corpus root). Pass the corpus directory as ``root`` and the output directory as ``cache_root`` (#1991)."));
        }
        Ok(saved)
    }
}
/// On-disk position of one cache entry, from [`ExtractionCache::locate`].
#[derive(Clone, Debug)]
pub struct CacheEntryLocation {
    pub entry: PathBuf,
    /// Found under the unversioned prompt layout of an older extraction.
    pub legacy: bool,
}
/// Outcome of parsing a located entry, from [`ExtractionCache::parse_located`].
#[derive(Debug)]
pub enum LocatedEntry {
    Hit(Value),
    Corrupt,
    Miss,
}
/// Own this guard for an embedded run; dropping it flushes the stat index.
/// The standalone application flushes its process-wide instance at shutdown.
#[derive(Default)]
pub struct CacheSession(pub ExtractionCache);
impl std::ops::Deref for CacheSession {
    type Target = ExtractionCache;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl std::ops::DerefMut for CacheSession {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
impl Drop for CacheSession {
    fn drop(&mut self) {
        self.0.flush()
    }
}
#[derive(serde::Serialize, serde::Deserialize)]
pub struct WordCountTicket {
    pub key: String,
    pub st: Option<Stat>,
    pub observed_at_ns: i64,
}
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum WordCountLookup {
    Hit { value: Value },
    Missing { ticket: WordCountTicket },
}
/// One file's outcome in [`ExtractionCache::cached_word_counts`].
enum WordCount {
    Hit(Value),
    Counted(WordCountTicket, Value),
}
fn empty_group() -> Value {
    json!({"nodes":[],"edges":[],"hyperedges":[]})
}
pub fn group_partial(v: &Value) -> bool {
    ["nodes", "edges", "hyperedges"].iter().any(|k| {
        ar(&v[*k])
            .iter()
            .any(|v| v.is_object() && truth(&v["_partial"]))
    })
}
#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SemanticOptions {
    pub root: PathBuf,
    pub cache_root: Option<PathBuf>,
    pub mode: Option<String>,
    pub prompt: Option<Prompt>,
    pub prompt_file: Option<PathBuf>,
    pub merge_existing: bool,
    pub allowed_source_files: Option<Vec<String>>,
    pub partial_source_files: Option<Vec<String>>,
}
impl SemanticOptions {
    pub fn cache_options(&self) -> CacheOptions {
        CacheOptions {
            root: self.root.clone(),
            kind: self
                .mode
                .as_ref()
                .map(|s| format!("semantic-{s}"))
                .unwrap_or("semantic".into()),
            cache_root: self.cache_root.clone(),
            prompt: self.prompt.clone(),
            prompt_file: self.prompt_file.clone(),
            ..Default::default()
        }
    }
}
fn compact_ascii(v: &Value) -> Result<Vec<u8>> {
    let mut full = vec![];
    python_json::write(&mut full, v, None, true).map_err(crate::Error::from)?;
    let mut in_string = false;
    let mut escape = false;
    let mut out = vec![];
    for b in full {
        if b == b'"' && !escape {
            in_string = !in_string;
        }
        if in_string || b != b' ' {
            out.push(b);
        }
        escape = b == b'\\' && !escape;
    }
    Ok(out)
}
/// Write a file's syntax facts beside its AST entry (see
/// [`ExtractionCache::syntax_dir`]). They are an optimisation: a failed
/// write only means the next run parses the file.
fn write_syntax(dir: &Path, hash: &str, bytes: &[u8]) {
    let _ = fs::create_dir_all(dir)
        .map_err(crate::Error::from)
        .and_then(|()| {
            atomic_write(
                &dir.join(format!("{hash}.json")),
                bytes,
                &format!("{hash}."),
            )
        });
}
/// Whether `p` is a file to hash or to cache for: not a path on another
/// machine than the share `home` the project is on (none for a local one),
/// nor one through a link to another machine (GHSA-g6c9-j4vm-mwq4).
fn local_file(p: &Path, home: &Option<String>) -> bool {
    !crate::fsutil::leaves_share(home.as_deref(), p) && crate::fsutil::may_follow(p) && p.is_file()
}
/// Whether a cache entry is a regular file. Graphicle writes its entries as
/// regular files, so a symbolic link in their place (one a repository
/// shipped) is no entry and is not followed (GHSA-g6c9-j4vm-mwq4).
fn regular_entry(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}
const MAX_CACHE_SOURCE_BYTES: u64 = 128 << 20;
const MAX_CACHE_ENTRY_BYTES: u64 = 64 << 20;

fn read_cache_source_bounded(path: &Path) -> Result<Vec<u8>> {
    if !crate::fsutil::may_follow(path) {
        return Err(crate::Error::Io(crate::fsutil::refused()));
    }
    let meta = fs::metadata(path).map_err(|e| crate::io_compat::read_error(&e, path))?;
    if !meta.is_file() {
        return Err(crate::Error::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        )));
    }
    let file = fs::File::open(path).map_err(|e| crate::io_compat::read_error(&e, path))?;
    let fmeta = file
        .metadata()
        .map_err(|e| crate::io_compat::read_error(&e, path))?;
    if !fmeta.is_file() {
        return Err(crate::Error::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        )));
    }
    let mut raw = Vec::new();
    let _ = raw
        .try_reserve_exact(usize::try_from(fmeta.len().min(MAX_CACHE_SOURCE_BYTES)).unwrap_or(0));
    std::io::Read::read_to_end(&mut file.take(MAX_CACHE_SOURCE_BYTES + 1), &mut raw)
        .map_err(|e| crate::io_compat::read_error(&e, path))?;
    if raw.len() as u64 > MAX_CACHE_SOURCE_BYTES {
        return Err(crate::Error::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "source file exceeds maximum cache hash size",
        )));
    }
    Ok(raw)
}

/// A cache file's text, read without following a link at its name
/// ([`crate::fsutil::open_no_follow`]).
fn read_entry(path: &Path) -> std::io::Result<String> {
    let file = crate::fsutil::open_no_follow(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut text = String::new();
    std::io::Read::read_to_string(&mut file.take(MAX_CACHE_ENTRY_BYTES + 1), &mut text)?;
    if text.len() as u64 > MAX_CACHE_ENTRY_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "cache entry exceeds maximum size",
        ));
    }
    Ok(text)
}
/// The error for a cache folder that leads to another machine.
fn refused_cache(path: &Path) -> crate::Error {
    crate::Error::Io(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        format!(
            "{} leads to another machine; the cache there is not used",
            ps(path)
        ),
    ))
}
fn atomic_write(path: &Path, bytes: &[u8], prefix: &str) -> Result<()> {
    let parent = path.parent().ok_or("cache entry has no parent")?;
    let mut f = tempfile::Builder::new()
        .prefix(prefix)
        .suffix(".tmp")
        .tempfile_in(parent)
        .map_err(crate::Error::from)?;
    f.write_all(bytes).map_err(crate::Error::from)?;
    let temp = f.into_temp_path();
    paths::os_replace_with_fallback(&temp, path).map_err(crate::Error::from)?;
    Ok(())
}
/// `_cache_entry_path` (Graphify 0.9.123, c423a05f, #1709): a semantic
/// entry lives in the shard of its first two hex digits inside its
/// namespace; an older flat entry there is still read.
fn entry_path(dir: &Path, kind: &str, hash: &str, for_write: bool) -> PathBuf {
    let flat = dir.join(format!("{hash}.json"));
    if kind.starts_with("semantic") && hash.len() >= 2 && hash.is_char_boundary(2) {
        let shard = dir.join(&hash[..2]).join(format!("{hash}.json"));
        if for_write || regular_entry(&shard) {
            return shard;
        }
    }
    flat
}
fn json_files(dir: &Path, recursive: bool, files: &mut Vec<PathBuf>) {
    // A cache folder that is a link (one a repository shipped) is not
    // listed: its files are no entries of this cache, and clearing the cache
    // would remove them (GHSA-g6c9-j4vm-mwq4).
    if !real_folder(dir) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().is_some_and(|s| s == "json") {
            files.push(p.clone())
        }
        // The entry's own type: a link is not followed.
        if recursive && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            json_files(&p, true, files)
        }
    }
}
/// Whether `text` is a digest as this cache writes it (SHA-256, 64 lower-case
/// hexadecimal digits), so it can be the name of a file in the cache.
pub(crate) fn is_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
/// Whether `dir` is a folder itself, not a link to one.
fn real_folder(dir: &Path) -> bool {
    fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0.1.21: a cache shipped with the repository does not make Graphicle
    /// look at another machine: a cache folder linked away is refused, an
    /// entry linked away is a miss, a stored path on another machine is
    /// blanked on a hit, and an index key on another machine is dropped
    /// (on Unix `//x` is the local `/x`: a look through it would succeed).
    #[cfg(unix)]
    #[test]
    fn a_shipped_cache_does_not_reach_another_machine() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::fsutil::resolve_missing(dir.path()).unwrap();
        let elsewhere = root.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let entry_text = r#"{"nodes":[{"id":"a","label":"a","source_file":"//host/share/a.py"}],"edges":[{"source":"a","target":"a","relation":"calls","target_file":"//host/share/b.py"}]}"#;
        fs::write(elsewhere.join("x.json"), entry_text).unwrap();
        let options = CacheOptions {
            root: root.clone(),
            ..Default::default()
        };
        let source = root.join("a.py");
        fs::write(&source, "x = 1\n").unwrap();
        let _scan = crate::fsutil::begin_scan(&root);

        let plain = root.join("plain.json");
        fs::write(&plain, entry_text).unwrap();
        let location = CacheEntryLocation {
            entry: plain,
            legacy: false,
        };
        match ExtractionCache::parse_located(&location, &source, &options).unwrap() {
            LocatedEntry::Hit(value) => {
                assert!(!value.to_string().contains("//host"), "{value}");
            }
            _ => panic!("expected a hit"),
        }
        let linked = root.join("linked.json");
        std::os::unix::fs::symlink(format!("/{}", elsewhere.join("x.json").display()), &linked)
            .unwrap();
        assert!(!regular_entry(&linked));
        let location = CacheEntryLocation {
            entry: linked,
            legacy: false,
        };
        assert!(matches!(
            ExtractionCache::parse_located(&location, &source, &options).unwrap(),
            LocatedEntry::Miss
        ));

        let out = root.join("out");
        fs::create_dir_all(out.join("cache")).unwrap();
        fs::write(
            out.join("cache/stat-index.json"),
            r#"{"//host/share/x.py": {"hash": "0"}, "a.py": {"hash": "1"}}"#,
        )
        .unwrap();
        let mut cache = ExtractionCache {
            output: "out".into(),
            ..Default::default()
        };
        cache.ensure_index(&root, None).unwrap();
        assert!(cache.stat_index.keys().all(|k| !k.contains("//host")));
        assert_eq!(cache.stat_index.len(), 1);

        let linked_out = root.join("linked-out");
        fs::create_dir_all(&linked_out).unwrap();
        std::os::unix::fs::symlink(
            format!("/{}", elsewhere.display()),
            linked_out.join("cache"),
        )
        .unwrap();
        let linked_cache = ExtractionCache {
            output: "linked-out".into(),
            ..Default::default()
        };
        assert!(linked_cache.base(&root).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_cache_folder_linked_on_this_computer_is_named_as_such() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::fsutil::resolve_missing(dir.path()).unwrap();
        fs::create_dir_all(root.join("out/cache")).unwrap();
        fs::create_dir(root.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(root.join("elsewhere"), root.join("out/cache/semantic"))
            .unwrap();
        let mut cache = ExtractionCache {
            output: "out".into(),
            ..Default::default()
        };
        let error = cache.cache_dir(&root, "semantic", None).unwrap_err();
        assert!(error.to_string().contains("is a link"), "{error}");
    }

    /// 0.1.21 review (r3): a cache folder a repository shipped as a link is
    /// neither listed, cleared nor cleaned through; a stored target file or
    /// a model's `source_file` on another machine is not looked at, in a
    /// scan or not (on Unix `//x` is the local `/x`: a look would find it).
    #[cfg(unix)]
    #[test]
    fn linked_cache_folders_and_remote_names_are_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let base = crate::fsutil::resolve_missing(dir.path()).unwrap();
        let root = base.join("repo");
        fs::create_dir_all(&root).unwrap();
        let elsewhere = base.join("elsewhere");
        fs::create_dir_all(elsewhere.join("vold")).unwrap();
        fs::write(elsewhere.join("keep.json"), "{}").unwrap();
        fs::write(elsewhere.join("vold/x.json"), "{}").unwrap();
        let cache_dir = root.join("out/cache");
        fs::create_dir_all(cache_dir.join("ast")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, cache_dir.join("semantic")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, cache_dir.join("syntax")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, cache_dir.join("ast/vstale")).unwrap();
        fs::write(cache_dir.join("ast/old.json"), "{}").unwrap();
        let mut cache = ExtractionCache {
            output: "out".into(),
            ..Default::default()
        };
        cache.clear(&root).unwrap();
        assert!(!cache_dir.join("ast/old.json").exists());
        assert!(elsewhere.join("keep.json").exists());
        assert!(elsewhere.join("vold/x.json").exists());
        cache.cleanup_stale(&cache_dir.join("syntax"), &cache_dir.join("syntax/vnow"));
        cache.cleanup_stale(&cache_dir.join("ast"), &cache_dir.join("ast/vnow"));
        assert!(elsewhere.join("vold/x.json").exists());
        assert!(elsewhere.join("keep.json").exists());
        assert!(fs::symlink_metadata(cache_dir.join("ast/vstale")).is_ok());

        let source = root.join("a.py");
        fs::write(&source, "x = 1\n").unwrap();
        fs::write(elsewhere.join("b.py"), "y = 1\n").unwrap();
        let entry = root.join("entry.json");
        let mut stored = json!({"nodes":[{"id":"a","source_file":"a.py"}],"edges":[]});
        stored[CACHED_TARGETS_KEY] = json!([format!("/{}", elsewhere.join("b.py").display())]);
        fs::write(&entry, stored.to_string()).unwrap();
        let options = CacheOptions {
            root: root.clone(),
            ..Default::default()
        };
        let location = CacheEntryLocation {
            entry,
            legacy: false,
        };
        assert!(matches!(
            ExtractionCache::parse_located(&location, &source, &options).unwrap(),
            LocatedEntry::Miss
        ));

        let doc = elsewhere.join("doc.md");
        fs::write(&doc, "a note\n").unwrap();
        let node = json!({"id":"doc","label":"doc","file_type":"document",
            "source_file": format!("/{}", doc.display())});
        let options = SemanticOptions {
            root: root.clone(),
            ..Default::default()
        };
        assert_eq!(cache.save_semantic(&[node], &[], &[], &options).unwrap(), 0);
    }

    #[test]
    fn embedded_session_flushes_when_its_owner_leaves_scope() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("a.txt");
        fs::write(&file, "text").unwrap();
        let index = root.path().join("cache-output/cache/stat-index.json");
        {
            let mut session = CacheSession::default();
            session.output = "cache-output".into();
            session.file_hash(&file, root.path(), None).unwrap();
            assert!(!index.exists());
        }
        let stored: Value = serde_json::from_slice(&fs::read(index).unwrap()).unwrap();
        assert!(stored.get("a.txt").is_some());
    }

    /// A tree with plain files, a Markdown front-matter file, a symlinked
    /// directory, a duplicate path, a missing path and a directory.
    fn corpus() -> (tempfile::TempDir, Vec<PathBuf>) {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("src");
        fs::create_dir_all(src.join("deep/er")).unwrap();
        let mut paths = vec![];
        for i in 0..40 {
            let p = src
                .join(if i % 3 == 0 { "deep/er" } else { "." })
                .join(format!("f{i}.py"));
            fs::write(&p, format!("x = {i}\n")).unwrap();
            paths.push(p);
        }
        fs::write(
            src.join("notes.md"),
            "---\ntitle: t\n---\nbody words here\n",
        )
        .unwrap();
        paths.push(src.join("notes.md"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(src.join("deep"), root.path().join("linked")).unwrap();
            paths.push(root.path().join("linked/er/f0.py"));
        }
        paths.push(paths[1].clone());
        paths.push(src.join("missing.py"));
        paths.push(src.join("deep"));
        (root, paths)
    }

    /// The stat index as written, without the observation clock.
    fn index_without_clock(cache: &ExtractionCache) -> Value {
        let mut index = Value::Object(cache.stat_index.clone());
        for entry in index.as_object_mut().unwrap().values_mut() {
            entry.as_object_mut().unwrap().shift_remove("indexed_at_ns");
        }
        index
    }

    #[test]
    fn batched_hashes_match_hashing_one_by_one() {
        let (root, paths) = corpus();
        let refs = paths.iter().map(PathBuf::as_path).collect::<Vec<_>>();
        // Old enough that the second pass is served from the index.
        let now = clock_ns() + 10 * MTIME_GRANULARITY_NS;
        for pass in 0..2 {
            let mut serial = ExtractionCache {
                now_ns: Some(now),
                ..Default::default()
            };
            let mut batched = ExtractionCache {
                now_ns: Some(now),
                ..Default::default()
            };
            if pass == 1 {
                for cache in [&mut serial, &mut batched] {
                    cache.ensure_index(root.path(), None).unwrap();
                    for p in &refs {
                        let _ = cache.file_hash(p, root.path(), None);
                    }
                }
            }
            let one = refs
                .iter()
                .map(|p| {
                    serial
                        .file_hash(p, root.path(), None)
                        .map_err(|e| e.to_string())
                })
                .collect::<Vec<_>>();
            let many = batched
                .file_hashes(&refs, root.path(), None, 8)
                .into_iter()
                .map(|r| r.map_err(|e| e.to_string()))
                .collect::<Vec<_>>();
            assert_eq!(one, many, "pass {pass}");
            assert!(one.iter().filter(|r| r.is_err()).count() == 2);
            assert_eq!(index_without_clock(&serial), index_without_clock(&batched));
            assert_eq!(
                serial.stat_index.keys().collect::<Vec<_>>(),
                batched.stat_index.keys().collect::<Vec<_>>()
            );
            // One by one, the repeated path is served by the entry its first
            // occurrence just wrote; a batch hashes both occurrences.
            assert_eq!(
                serial.source_reads + usize::from(pass == 0),
                batched.source_reads,
                "pass {pass}"
            );
        }
    }

    #[test]
    fn batched_word_counts_match_counting_one_by_one() {
        let (root, paths) = corpus();
        let files = paths
            .iter()
            .filter(|p| p.is_file())
            .map(PathBuf::as_path)
            .collect::<Vec<_>>();
        let count = |p: &Path| json!(fs::read(p).map(|b| b.len()).unwrap_or(0));
        let mut serial = ExtractionCache {
            now_ns: Some(clock_ns()),
            ..Default::default()
        };
        let one = files
            .iter()
            .map(|p| {
                serial
                    .cached_word_count(p, root.path(), |p| Ok(count(p)), None)
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let mut batched = ExtractionCache {
            now_ns: serial.now_ns,
            ..Default::default()
        };
        let many = batched
            .cached_word_counts(&files, root.path(), None, 8, count)
            .unwrap();
        assert_eq!(one, many);
        assert_eq!(index_without_clock(&serial), index_without_clock(&batched));
        assert_eq!(serial.computed_word_counts, batched.computed_word_counts);
    }

    #[test]
    fn shared_saves_write_the_entry_the_sequential_save_writes() {
        let (root, paths) = corpus();
        let options = CacheOptions {
            root: root.path().into(),
            cache_root: Some(root.path().into()),
            ..Default::default()
        };
        let record = json!({"nodes":[{"id":"a","source_file":"src/f1.py"}],"edges":[]});
        let path = &paths[1];
        let bytes = ExtractionCache::encode_entry(path, &record, &options).unwrap();
        let mut sequential = ExtractionCache {
            output: "seq-out".into(),
            ..Default::default()
        };
        sequential
            .save_encoded(path, &bytes, &options, None)
            .unwrap();
        let mut shared = ExtractionCache {
            output: "shared-out".into(),
            ..Default::default()
        };
        assert!(shared.shared_ast_dir(&options).is_none());
        // Locating prepares the directory the shared save needs.
        assert!(shared.locate(path, &options).unwrap().is_none());
        let dir = shared.shared_ast_dir(&options).unwrap();
        let memo = HashMemo::shared(shared.granularity());
        let (probe, written) =
            shared.save_encoded_shared(path, &bytes, &options, &dir, &memo, None);
        written.unwrap();
        shared.apply_hash(probe.unwrap()).unwrap();
        let entries = |out: &str| {
            let mut found = vec![];
            json_files(&root.path().join(out).join("cache"), true, &mut found);
            found
                .into_iter()
                .filter(|p| p.file_name().unwrap() != "stat-index.json")
                .map(|p| {
                    (
                        p.strip_prefix(root.path().join(out)).unwrap().to_path_buf(),
                        fs::read(&p).unwrap(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(entries("seq-out"), entries("shared-out"));
        assert_eq!(entries("seq-out").len(), 1);
        assert_eq!(
            index_without_clock(&sequential),
            index_without_clock(&shared)
        );
    }

    #[test]
    fn a_later_root_rebinds_the_stat_index_to_its_own_file() {
        // Graphify 985a017 (#3989): the index bound to the first root forever.
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        fs::write(a.path().join("a.py"), "x = 1\n").unwrap();
        fs::write(b.path().join("b.py"), "y = 2\n").unwrap();
        let now = clock_ns() + 10 * MTIME_GRANULARITY_NS;
        let mut cache = ExtractionCache {
            now_ns: Some(now),
            ..Default::default()
        };
        cache
            .file_hash(&a.path().join("a.py"), a.path(), None)
            .unwrap();
        cache
            .file_hash(&b.path().join("b.py"), b.path(), None)
            .unwrap();
        cache.flush();
        let keys = |root: &Path| {
            let file = cache.stat_file(&resolve(root).unwrap()).unwrap();
            let raw: Map<String, Value> =
                serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
            raw.keys().cloned().collect::<Vec<_>>()
        };
        assert_eq!(keys(a.path()), ["a.py"]);
        assert_eq!(keys(b.path()), ["b.py"]);
        assert!(cache.warnings.iter().any(|w| w.contains("#3989")));
        // Same root again: no rebind and no further warning.
        let warned = cache.warnings.len();
        cache.ensure_index(b.path(), None).unwrap();
        assert_eq!(cache.warnings.len(), warned);
    }

    /// 0.1.21 review (r6): when the cache folder itself is a link a
    /// repository shipped, clearing the cache lists nothing below it (the
    /// folders under the link would otherwise be cleared where it leads).
    #[cfg(unix)]
    #[test]
    fn a_linked_cache_folder_is_not_cleared_through() {
        let dir = tempfile::tempdir().unwrap();
        let base = crate::fsutil::resolve_missing(dir.path()).unwrap();
        let root = base.join("repo");
        fs::create_dir_all(root.join("out")).unwrap();
        let elsewhere = base.join("elsewhere");
        for kind in ["ast", "semantic", "semantic-deep"] {
            fs::create_dir_all(elsewhere.join(kind)).unwrap();
            fs::write(elsewhere.join(kind).join("keep.json"), "{}").unwrap();
        }
        fs::write(elsewhere.join("keep.json"), "{}").unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join("out/cache")).unwrap();
        let cache = ExtractionCache {
            output: "out".into(),
            ..Default::default()
        };
        assert!(cache.cached_files(&root).unwrap().is_empty());
        cache.clear(&root).unwrap();
        for kind in ["ast", "semantic", "semantic-deep"] {
            assert!(elsewhere.join(kind).join("keep.json").exists(), "{kind}");
        }
        assert!(elsewhere.join("keep.json").exists());
    }
}
