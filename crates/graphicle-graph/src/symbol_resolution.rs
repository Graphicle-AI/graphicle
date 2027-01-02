// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/symbol_resolution.py
//! Port of graphify/symbol_resolution.py with native Python syntax parsing.
use crate::{
    Result, extractors::base::file_stem, fsutil, ids::make_id, path_syntax, paths, python_compat,
    security,
};
use rustpython_parser::{Parse, ast};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    path::{Component, Path, PathBuf},
};
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImportedSymbol {
    pub local_name: String,
    pub imported_name: String,
    pub module_stem: String,
    pub source_file: String,
    pub source_location: String,
}
type Labels = BTreeMap<String, Vec<String>>;
pub type PythonSymbolIndex = BTreeMap<(String, String), Vec<String>>;
fn text(node: &Value, field: &str) -> String {
    node.get(field)
        .map(python_compat::string)
        .unwrap_or_default()
}
fn strip(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}
fn get(node: &Value, field: &str, default: Value) -> Value {
    node.get(field).cloned().unwrap_or(default)
}
pub fn normalise_callable_label(label: &str) -> String {
    strip(label)
        .trim_matches(['(', ')'])
        .trim_start_matches('.')
        .to_lowercase()
}
pub fn node_is_resolvable_symbol(node: &Value) -> bool {
    if node["file_type"].as_str() != Some("code") {
        return false;
    }
    let label = text(node, "label");
    let label = strip(&label);
    !label.is_empty()
        && ![".py", ".js", ".ts", ".tsx", ".java", ".go", ".rs"]
            .iter()
            .any(|ext| label.ends_with(ext))
        && !normalise_callable_label(label).is_empty()
}
/// `build_label_index`: label -> node ids for conservative cross-file
/// resolution. With `edges`, an enum member (the target of a `case_of` edge)
/// is never indexed: it is not a call target, and its name can collide with
/// an unrelated bare name (#4245).
pub fn build_label_index(nodes: &[Value], edges: Option<&[Value]>) -> Labels {
    let case_of = edges
        .into_iter()
        .flatten()
        .filter(|e| e.is_object() && e["relation"] == "case_of")
        .filter_map(|e| e.get("target").and_then(python_compat::scalar_key))
        .collect::<std::collections::BTreeSet<_>>();
    let mut index = Labels::new();
    for node in nodes {
        if node_is_resolvable_symbol(node)
            && truthy(&node["id"])
            && python_compat::scalar_key(&node["id"]).is_none_or(|id| !case_of.contains(&id))
        {
            let label = normalise_callable_label(&text(node, "label"));
            if !label.is_empty() {
                index.entry(label).or_default().push(text(node, "id"));
            }
        }
    }
    index
}
pub fn existing_edge_pairs(edges: &[Value]) -> HashSet<(String, String, String)> {
    edges
        .iter()
        .filter(|edge| truthy(&edge["source"]) && truthy(&edge["target"]))
        .map(|edge| {
            (
                text(edge, "source"),
                text(edge, "target"),
                text(edge, "relation"),
            )
        })
        .collect()
}
pub fn iter_raw_calls(per_file: &[Value]) -> Vec<&Value> {
    per_file
        .iter()
        .filter_map(|result| result.get("raw_calls").and_then(Value::as_array))
        .flatten()
        .filter(|call| call.is_object())
        .collect()
}
pub fn module_stem(module: Option<&str>) -> String {
    module
        .unwrap_or("")
        .trim_matches('.')
        .rsplit('.')
        .next()
        .unwrap_or("")
        .into()
}
pub fn parse_python_import_aliases(path: &Path) -> BTreeMap<String, ImportedSymbol> {
    let mut aliases = BTreeMap::new();
    // `_read_source_text(path, warn=False)` (0.9.78): a file that is not UTF-8
    // is decoded as its extractor read it, not with replacement characters.
    let Ok(source) = crate::extractors::base::read_source_text(path, false) else {
        return aliases;
    };
    // A UTF-8 BOM is kept as text, then ast.parse rejects it. RustPython
    // accepts it as an encoding marker, so enforce the source contract.
    if source.starts_with('\u{feff}') {
        return aliases;
    }
    let source_file = fsutil::path_string(path);
    let Ok(tree) = ast::Suite::parse(&source, &source_file) else {
        return aliases;
    };
    for node in tree {
        let ast::Stmt::ImportFrom(import) = node else {
            continue;
        };
        let stem = module_stem(import.module.as_ref().map(|m| m.as_str()))
            .nfkc()
            .collect::<String>();
        if stem.is_empty() {
            continue;
        }
        let offset = u32::from(import.range.start()) as usize;
        let line = source.as_bytes()[..offset.min(source.len())]
            .iter()
            .filter(|&&c| c == b'\n')
            .count()
            + 1;
        for alias in import.names {
            let imported_name: String = alias.name.as_str().nfkc().collect();
            if imported_name == "*" {
                continue;
            }
            let local_name = alias.asname.as_ref().map_or_else(
                || imported_name.clone(),
                |name| name.as_str().nfkc().collect(),
            );
            aliases.insert(
                local_name.clone(),
                ImportedSymbol {
                    local_name,
                    imported_name,
                    module_stem: stem.clone(),
                    source_file: source_file.clone(),
                    source_location: format!("L{line}"),
                },
            );
        }
    }
    aliases
}
pub fn node_source_stem(node: &Value) -> String {
    let source = text(node, "source_file");
    if source.is_empty() {
        return String::new();
    }
    let parts = path_syntax::posix_parts(&source);
    let name = path_syntax::posix_name(&parts);
    let suffix = path_syntax::suffix(name);
    name[..name.len() - suffix.len()].into()
}
pub fn build_python_symbol_index(nodes: &[Value]) -> PythonSymbolIndex {
    let mut index = PythonSymbolIndex::new();
    for node in nodes {
        if !node_is_resolvable_symbol(node) || !truthy(&node["id"]) {
            continue;
        }
        let stem = node_source_stem(node);
        let label = normalise_callable_label(&text(node, "label"));
        if !stem.is_empty() && !label.is_empty() {
            index
                .entry((stem, label))
                .or_default()
                .push(text(node, "id"));
        }
    }
    index
}
pub fn find_unique_python_symbol(
    index: &PythonSymbolIndex,
    imported: &ImportedSymbol,
) -> Option<String> {
    let candidates = index.get(&(
        imported.module_stem.clone(),
        imported.imported_name.to_lowercase(),
    ))?;
    (candidates.len() == 1).then(|| candidates[0].clone())
}
/// A Python file by its effective suffix (`.graphiclerc` declarations, #2961).
fn is_py(path: &Path) -> bool {
    crate::rcfile::effective_suffix(path) == ".py"
}
/// A stored `source_location` as text; empty when it says nothing.
fn location_text(location: &Value) -> String {
    if truthy(location) {
        python_compat::string(location)
    } else {
        String::new()
    }
}
pub fn resolve_python_import_guided_calls(
    per_file: &[Value],
    paths: &[PathBuf],
    nodes: &[Value],
    edges: &[Value],
) -> Vec<Value> {
    resolve_python_import_guided_calls_with(
        per_file,
        paths,
        nodes,
        edges,
        parse_python_import_aliases,
    )
}
pub fn resolve_python_import_guided_calls_with(
    per_file: &[Value],
    paths: &[PathBuf],
    nodes: &[Value],
    edges: &[Value],
    aliases_for: impl Fn(&Path) -> BTreeMap<String, ImportedSymbol>,
) -> Vec<Value> {
    let index = build_python_symbol_index(nodes);
    // One edge per call site (Graphify 0.9.133, #6220): the build folds the
    // sites of a pair. A calls edge without a location covers its pair.
    let mut known: HashSet<(String, String, String)> = edges
        .iter()
        .filter(|e| e["relation"] == "calls" && truthy(&e["source"]) && truthy(&e["target"]))
        .map(|e| {
            (
                text(e, "source"),
                text(e, "target"),
                location_text(&e["source_location"]),
            )
        })
        .collect();
    let mut by_file = HashMap::new();
    for (i, path) in paths.iter().enumerate().filter(|(_, path)| is_py(path)) {
        by_file.insert(
            fsutil::path_string(path),
            per_file.get(i).unwrap_or(&Value::Null),
        );
    }
    let mut resolved = Vec::new();
    for path in paths.iter().filter(|path| is_py(path)) {
        let file = fsutil::path_string(path);
        let aliases = aliases_for(path);
        if aliases.is_empty() {
            continue;
        }
        for call in by_file
            .get(&file)
            .and_then(|value| value.get("raw_calls"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|v| v.is_object())
        {
            if truthy(&call["is_member_call"]) {
                continue;
            }
            let callee = text(call, "callee");
            let callee = strip(&callee);
            if callee.is_empty() {
                continue;
            }
            let Some(imported) = aliases.get(callee) else {
                continue;
            };
            let Some(target) = find_unique_python_symbol(&index, imported) else {
                continue;
            };
            let caller = text(call, "caller_nid");
            if caller.is_empty() || caller == target {
                continue;
            }
            let location = if truthy(&call["source_location"]) {
                call["source_location"].clone()
            } else {
                json!(imported.source_location)
            };
            let pair = |location: String| (caller.clone(), target.clone(), location);
            if known.contains(&pair(String::new())) || !known.insert(pair(location_text(&location)))
            {
                continue;
            }
            let metadata = security::sanitize_metadata(Some(
                &json!({"resolver":"python_import_guided","local_name":imported.local_name,"imported_name":imported.imported_name,"module_stem":imported.module_stem,"import_source_location":imported.source_location}),
            ));
            resolved.push(json!({"source":caller,"target":target,"relation":"calls","context":"import_guided_call","confidence":"EXTRACTED","confidence_score":1.0,
                "source_file":get(call,"source_file",json!(file)),"source_location":location,"weight":1.0,"metadata":metadata}));
        }
    }
    resolved
}
thread_local! {
    /// The scan root the resolvers running on this thread read a relative
    /// source file from ([`crate_base`]).
    static CRATE_BASE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}
/// Until dropped, [`rust_crate_root`] on this thread joins a relative source
/// file to a scan root: an incremental run's unchanged nodes keep relative
/// paths beside the fresh files' absolute ones, and both are of one crate.
pub(crate) struct CrateBase(Option<PathBuf>);
pub(crate) fn crate_base(root: &Path) -> CrateBase {
    CrateBase(CRATE_BASE.replace(Some(fsutil::plain_root(root))))
}
impl Drop for CrateBase {
    fn drop(&mut self) {
        CRATE_BASE.set(self.0.take());
    }
}
/// `_rust_crate_root` (Graphify 0.9.101): the crate a Rust file belongs to,
/// the nearest directory holding a `Cargo.toml`, else the directory above the
/// nearest `src`; `None` for a flat layout.
pub(crate) fn rust_crate_root(source_file: &str) -> Option<String> {
    let base = CRATE_BASE.with_borrow(Clone::clone);
    let joined;
    let path = match &base {
        Some(base) => {
            joined = base.join(source_file);
            joined.as_path()
        }
        None => Path::new(source_file),
    };
    for parent in path.ancestors().skip(1) {
        if crate::inputs::is_file(&parent.join("Cargo.toml")) {
            // Built from its parts, as below: on Windows a fresh file's path
            // is spelled with `/` and one joined to the root with `\`.
            let folder = parent.components().collect::<PathBuf>();
            return Some(folder.to_string_lossy().into_owned());
        }
    }
    let parts = path.components().collect::<Vec<_>>();
    let dirs = &parts[..parts.len().saturating_sub(1)];
    let src = dirs.iter().rposition(|c| c.as_os_str() == "src")?;
    Some(
        parts[..src]
            .iter()
            .collect::<PathBuf>()
            .to_string_lossy()
            .into_owned(),
    )
}
/// `rust_scoped_call_survivors` (Graphify 0.9.101): the candidates a Rust
/// `module::function()` qualifier verifies, right to left against each
/// candidate's file path: the last segment is the defining module
/// (`<seg>.rs` or `<seg>/mod.rs`), each other segment the next parent
/// directory, stopping at `crate`/`super`/`self`. Only Rust free functions
/// of the caller's crate qualify; a bare `crate`/`super`/`self` or an
/// UpperCamelCase segment (a type) verifies none.
pub fn rust_scoped_call_survivors(
    qualifier: &str,
    candidates: &[String],
    source_of: &dyn Fn(&str) -> String,
    caller_file: &str,
    label_of: Option<&dyn Fn(&str) -> String>,
) -> Vec<String> {
    let segments = qualifier
        .split("::")
        .map(|s| s.split('<').next().unwrap_or("").trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    let Some(&last) = segments.last() else {
        return vec![];
    };
    if matches!(last, "crate" | "super" | "self")
        || last.chars().next().is_some_and(char::is_uppercase)
    {
        return vec![];
    }
    let mut roots: std::collections::HashMap<String, Option<String>> = Default::default();
    let mut root_of = |file: &str| {
        roots
            .entry(file.to_string())
            .or_insert_with(|| rust_crate_root(file))
            .clone()
    };
    let caller_crate = (!caller_file.is_empty())
        .then(|| root_of(caller_file))
        .flatten();
    let mut survivors = vec![];
    for candidate in candidates {
        let file = source_of(candidate);
        if !file.ends_with(".rs") {
            continue;
        }
        if label_of.is_some_and(|label| label(candidate).starts_with('.')) {
            continue;
        }
        if !caller_file.is_empty() && root_of(&file) != caller_crate {
            continue;
        }
        let path = Path::new(&file);
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let parent = path.parent().unwrap_or(Path::new(""));
        let mut cursor = if stem == last {
            parent
        } else if stem == "mod" && parent.file_name().is_some_and(|n| n == last) {
            parent.parent().unwrap_or(Path::new(""))
        } else {
            continue;
        };
        let mut matched = true;
        for &segment in segments[..segments.len() - 1].iter().rev() {
            if matches!(segment, "crate" | "super" | "self") {
                break;
            }
            if cursor.file_name().is_none_or(|n| n != segment) {
                matched = false;
                break;
            }
            cursor = cursor.parent().unwrap_or(Path::new(""));
        }
        if matched {
            survivors.push(candidate.clone());
        }
    }
    survivors
}
/// A package's library (its name in a path, and its file) and the crate root
/// files its manifest names by path.
#[derive(Default)]
struct RustPackage {
    library: Option<(String, PathBuf)>,
    roots: HashSet<PathBuf>,
}
/// The dependencies a manifest lists, by the name a path starts with, and
/// whether each is a folder here (`path = ".."`).
type RustDependencies = HashMap<String, bool>;
/// Where a Rust call's path leads (#133): the function of exactly the module
/// named, by the files' places in their crates and the inline modules the
/// extractor recorded. What one pass reads from disk is kept in it.
#[derive(Default)]
pub(crate) struct RustPaths {
    crates: std::cell::RefCell<HashMap<String, Option<PathBuf>>>,
    packages: std::cell::RefCell<HashMap<PathBuf, std::rc::Rc<RustPackage>>>,
    root_dirs: std::cell::RefCell<HashMap<PathBuf, bool>>,
    dependencies: std::cell::RefCell<HashMap<PathBuf, std::rc::Rc<RustDependencies>>>,
}
/// A module-qualified Rust call as the extractor recorded it: the qualifier
/// as written, and the module it names ("" when the file does not say).
pub(crate) struct RustScopedCall<'a> {
    pub qualifier: &'a str,
    pub path: &'a str,
    pub caller_file: &'a str,
}
/// What the resolver asks about a candidate id.
pub(crate) struct RustCandidates<'a> {
    pub source_of: &'a dyn Fn(&str) -> String,
    pub label_of: &'a dyn Fn(&str) -> String,
    pub modules_of: &'a dyn Fn(&str) -> Option<Value>,
}
/// Where a local path starts: a module's folder, and the one crate root file
/// it may name there (`None`: any).
struct RustScope {
    dir: PathBuf,
    root_file: Option<PathBuf>,
}
impl RustPaths {
    /// A source file under the scan root when relative.
    fn located(file: &str) -> PathBuf {
        match CRATE_BASE.with_borrow(Clone::clone) {
            Some(base) => base.join(file),
            None => PathBuf::from(file),
        }
    }
    fn crate_of(&self, file: &str) -> Option<PathBuf> {
        if let Some(found) = self.crates.borrow().get(file) {
            return found.clone();
        }
        let found = rust_crate_root(file).map(PathBuf::from);
        self.crates
            .borrow_mut()
            .insert(file.to_string(), found.clone());
        found
    }
    fn package(&self, root: &Path) -> std::rc::Rc<RustPackage> {
        if let Some(found) = self.packages.borrow().get(root) {
            return found.clone();
        }
        let package = std::rc::Rc::new(Self::read_package(root).unwrap_or_default());
        self.packages
            .borrow_mut()
            .insert(root.to_path_buf(), package.clone());
        package
    }
    /// Whether a path that starts with `head` leads into a package the
    /// caller's manifest takes from elsewhere (a registry or a repository),
    /// of which the project holds no source.
    pub(crate) fn published(&self, head: &str, caller: &str) -> bool {
        if !crate::extractors::rust::names_crate(head) {
            return false;
        }
        let Some(root) = self.crate_of(caller) else {
            return false;
        };
        let known = self.dependencies.borrow().get(&root).cloned();
        let known = known.unwrap_or_else(|| {
            let read = std::rc::Rc::new(Self::read_dependencies(&root));
            let mut all = self.dependencies.borrow_mut();
            all.insert(root.clone(), std::rc::Rc::clone(&read));
            read
        });
        known.get(head) == Some(&false)
    }
    fn read_dependencies(root: &Path) -> RustDependencies {
        let load = |folder: &Path| {
            let manifest = folder.join("Cargo.toml");
            if !crate::inputs::is_file(&manifest) {
                return None;
            }
            crate::inputs::content(&manifest);
            crate::cargo_introspect::load_toml(&manifest).ok()
        };
        let Some(data) = load(root) else {
            return RustDependencies::default();
        };
        // What `name.workspace = true` stands for, read when one is met.
        let shared = std::cell::LazyCell::new(|| {
            root.ancestors()
                .filter_map(load)
                .find_map(|data| data.get("workspace").cloned())
        });
        let mut found = RustDependencies::default();
        let targets = data.get("target").and_then(toml::Value::as_table);
        let tables = std::iter::once(&data).chain(targets.into_iter().flat_map(|t| t.values()));
        for table in tables {
            for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
                let listed = table.get(kind).and_then(toml::Value::as_table);
                for (name, entry) in listed.into_iter().flatten() {
                    let inherited = entry.get("workspace").and_then(toml::Value::as_bool);
                    let entry = match inherited {
                        Some(true) => shared
                            .as_ref()
                            .and_then(|w| w.get("dependencies")?.get(name)),
                        _ => Some(entry),
                    };
                    let here = entry.is_none_or(|entry| entry.get("path").is_some());
                    *found.entry(name.replace('-', "_")).or_default() |= here;
                }
            }
        }
        found
    }
    fn read_package(root: &Path) -> Option<RustPackage> {
        let manifest = root.join("Cargo.toml");
        if !crate::inputs::is_file(&manifest) {
            return None;
        }
        crate::inputs::content(&manifest);
        let data = crate::cargo_introspect::load_toml(&manifest).ok()?;
        let named = |table: Option<&toml::Value>, key: &str| {
            table
                .and_then(|t| t.get(key))
                .and_then(toml::Value::as_str)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        };
        // A target outside its package is not looked for: an absolute path
        // can name another machine (GHSA-g6c9-j4vm-mwq4).
        let inside = |path: String| {
            Path::new(&path)
                .components()
                .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
                .then(|| root.join(&path))
        };
        let package = Some(data.get("package")?);
        let lib = data.get("lib");
        let file = inside(named(lib, "path").unwrap_or_else(|| "src/lib.rs".into()));
        let library = named(lib, "name")
            .or_else(|| named(package, "name"))
            .zip(file.clone().filter(|file| crate::inputs::is_file(file)))
            .map(|(name, file)| (name.replace('-', "_"), file));
        let mut roots = ["bin", "test", "example", "bench"]
            .iter()
            .filter_map(|kind| data.get(*kind).and_then(toml::Value::as_array))
            .flatten()
            .filter_map(|target| named(Some(target), "path"))
            .chain(named(package, "build"))
            .filter_map(inside)
            .collect::<HashSet<_>>();
        roots.extend(file);
        Some(RustPackage { library, roots })
    }
    /// Whether a file is the root of a crate (a library, a program, a test,
    /// an example, a benchmark or a build script), by Cargo's layout or its
    /// manifest.
    fn is_root(&self, path: &Path, krate: Option<&Path>) -> bool {
        if path
            .file_name()
            .is_some_and(|name| name == "lib.rs" || name == "main.rs")
        {
            return true;
        }
        let (Some(krate), Some(parent)) = (krate, path.parent()) else {
            return false;
        };
        (parent == krate && path.file_name().is_some_and(|name| name == "build.rs"))
            || ["tests", "examples", "benches"]
                .iter()
                .any(|folder| parent == krate.join(folder))
            || parent == krate.join("src").join("bin")
            || self.package(krate).roots.contains(path)
    }
    /// The folder a file's child modules live in.
    fn module_dir(path: &Path, is_root: bool) -> PathBuf {
        let parent = path.parent().unwrap_or(Path::new(""));
        if is_root || path.file_name().is_some_and(|name| name == "mod.rs") {
            parent.to_path_buf()
        } else {
            parent.join(path.file_stem().unwrap_or_default())
        }
    }
    /// The folder of the crate root a file that is none itself belongs to:
    /// the nearest one above it, no higher than its package.
    fn crate_dir(&self, path: &Path, krate: &Path) -> Option<PathBuf> {
        let holds_root = |dir: &Path| {
            if let Some(found) = self.root_dirs.borrow().get(dir) {
                return *found;
            }
            let found = ["lib.rs", "main.rs"]
                .iter()
                .any(|name| crate::inputs::is_file(&dir.join(name)))
                || self
                    .package(krate)
                    .roots
                    .iter()
                    .any(|root| root.parent() == Some(dir) && crate::inputs::is_file(root));
            self.root_dirs.borrow_mut().insert(dir.to_path_buf(), found);
            found
        };
        path.ancestors()
            .skip(1)
            .take_while(|dir| dir.starts_with(krate))
            .find(|dir| holds_root(dir))
            .map(Path::to_path_buf)
    }
    /// Where a path of the caller's own crate starts, and what follows.
    fn scope<'p>(&self, path: &'p [&'p str], caller: &str) -> Option<(RustScope, &'p [&'p str])> {
        let file = Self::located(caller);
        let krate = self.crate_of(caller);
        let is_root = self.is_root(&file, krate.as_deref());
        let above = path.iter().take_while(|s| **s == "super").count();
        let (dir, rest) = match path[0] {
            "crate" if !is_root => (self.crate_dir(&file, krate.as_deref()?)?, &path[1..]),
            "super" if is_root => return None,
            "super" => (
                Self::module_dir(&file, false)
                    .ancestors()
                    .nth(above)?
                    .to_path_buf(),
                &path[above..],
            ),
            _ => (Self::module_dir(&file, is_root), &path[1..]),
        };
        let root_file = is_root.then_some(file);
        Some((RustScope { dir, root_file }, rest))
    }
    /// The free functions among `candidates` that the module `path` declares.
    fn exact(
        &self,
        path: &str,
        caller: &str,
        candidates: &[String],
        of: &RustCandidates<'_>,
    ) -> Vec<String> {
        let functions = candidates
            .iter()
            .filter(|id| {
                let label = (of.label_of)(id);
                !label.starts_with('.') && label.ends_with("()")
            })
            .cloned()
            .collect::<Vec<_>>();
        self.declared_in(path, caller, &functions, of)
    }
    /// The items among `candidates` that the module `path` declares.
    pub(crate) fn declared_in(
        &self,
        path: &str,
        caller: &str,
        candidates: &[String],
        of: &RustCandidates<'_>,
    ) -> Vec<String> {
        let segments = path.split("::").collect::<Vec<_>>();
        let outside = crate::extractors::rust::names_crate(segments[0]);
        let local = if outside {
            None
        } else {
            match self.scope(&segments, caller) {
                Some(scope) => Some(scope),
                None => return vec![],
            }
        };
        let matches = |id: &String| -> Option<bool> {
            let file = (of.source_of)(id);
            if !file.ends_with(".rs") {
                return None;
            }
            let krate = self.crate_of(&file);
            let place = Self::located(&file);
            let (dir, root_file, rest) = match &local {
                Some((scope, rest)) => (scope.dir.clone(), scope.root_file.clone(), *rest),
                None => {
                    let package = self.package(krate.as_deref()?);
                    let (name, lib) = package.library.as_ref()?;
                    if name != segments[0] {
                        return None;
                    }
                    let dir = lib.parent()?.to_path_buf();
                    (dir, Some(lib.clone()), &segments[1..])
                }
            };
            let is_root = self.is_root(&place, krate.as_deref());
            if is_root && root_file.is_some_and(|only| only != place) {
                return None;
            }
            let wanted = rest.iter().fold(dir, |dir, segment| dir.join(segment));
            let own = Self::module_dir(&place, is_root);
            let modules = (of.modules_of)(id);
            Some(match modules.as_ref().and_then(Value::as_array) {
                Some(modules) => modules.iter().filter_map(Value::as_str).any(|module| {
                    module
                        .split("::")
                        .filter(|segment| !segment.is_empty())
                        .fold(own.clone(), |dir, segment| dir.join(segment))
                        == wanted
                }),
                None => own == wanted,
            })
        };
        candidates
            .iter()
            .filter(|id| matches(id) == Some(true))
            .cloned()
            .collect()
    }
    /// The functions a call can mean: those of the module its path names,
    /// else what [`rust_scoped_call_survivors`] verifies. A path into another
    /// crate binds only in the workspace's crate of that name.
    pub(crate) fn targets(
        &self,
        call: &RustScopedCall<'_>,
        candidates: &[String],
        of: &RustCandidates<'_>,
    ) -> Vec<String> {
        if candidates.is_empty() {
            return vec![];
        }
        let verified = || {
            rust_scoped_call_survivors(
                call.qualifier,
                candidates,
                of.source_of,
                call.caller_file,
                Some(of.label_of),
            )
        };
        let names_crate = |path: &str| {
            crate::extractors::rust::names_crate(path.split("::").next().unwrap_or(""))
        };
        if call.path.is_empty() {
            let found = verified();
            return if found.is_empty() && names_crate(call.qualifier) {
                self.exact(call.qualifier, call.caller_file, candidates, of)
            } else {
                found
            };
        }
        let found = self.exact(call.path, call.caller_file, candidates, of);
        if found.is_empty() && !names_crate(call.path) {
            return verified();
        }
        found
    }
}
pub fn resolve_cross_file_raw_calls(
    per_file: &[Value],
    nodes: &[Value],
    edges: &[Value],
) -> Vec<Value> {
    let labels = build_label_index(nodes, Some(edges));
    let mut known = existing_edge_pairs(edges);
    let files: Map<String, Value> = nodes
        .iter()
        .filter(|n| truthy(&n["id"]))
        .map(|n| (text(n, "id"), json!(text(n, "source_file"))))
        .collect();
    let labels_by_id: std::collections::HashMap<String, String> = nodes
        .iter()
        .filter(|n| truthy(&n["id"]))
        .map(|n| (text(n, "id"), text(n, "label")))
        .collect();
    let modules_by_id: HashMap<String, &Value> = nodes
        .iter()
        .filter_map(|n| Some((text(n, "id"), n.get("_rust_fn_modules")?)))
        .collect();
    let rust_paths = RustPaths::default();
    let mut resolved = Vec::new();
    for call in iter_raw_calls(per_file) {
        let callee = text(call, "callee");
        let callee = strip(&callee);
        if callee.is_empty() || truthy(&call["is_member_call"]) {
            continue;
        }
        if truthy(&call["is_scoped_call"]) {
            // A Rust `module::function()` binds only through its verified
            // qualifier, never the bare name (Graphify 0.9.101, #908).
            let qualifier = text(call, "scope_qualifier");
            let qualifier = qualifier.trim();
            let source_of = |id: &str| {
                files
                    .get(id)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            };
            let label_of = |id: &str| labels_by_id.get(id).cloned().unwrap_or_default();
            let survivors = rust_paths.targets(
                &RustScopedCall {
                    qualifier,
                    path: &text(call, "rust_scope_path"),
                    caller_file: &text(call, "source_file"),
                },
                labels
                    .get(&callee.to_lowercase())
                    .map(Vec::as_slice)
                    .unwrap_or_default(),
                &RustCandidates {
                    source_of: &source_of,
                    label_of: &label_of,
                    modules_of: &|id| modules_by_id.get(id).map(|v| (*v).clone()),
                },
            );
            let [target] = survivors.as_slice() else {
                continue;
            };
            let caller = text(call, "caller_nid");
            if caller.is_empty()
                || caller == *target
                || !known.insert((caller.clone(), target.clone(), "calls".into()))
            {
                continue;
            }
            resolved.push(json!({"source":caller,"target":target,"relation":"calls","context":"call","confidence":"EXTRACTED","confidence_score":1.0,"source_file":get(call,"source_file",json!("")),"source_location":call["source_location"],"weight":1.0,"metadata":crate::security::sanitize_metadata(Some(&json!({"resolver":"rust_scoped_module_call","scope_qualifier":qualifier})))}));
            continue;
        }
        let Some(candidates) = labels.get(&callee.to_lowercase()) else {
            continue;
        };
        let target = if candidates.len() == 1 {
            Some(candidates[0].clone())
        } else {
            let candidates_files = candidates
                .iter()
                .map(|id| (id.clone(), files.get(id).cloned().unwrap_or(json!(""))))
                .collect();
            paths::disambiguate_ambiguous_candidates(
                candidates,
                &candidates_files,
                &text(call, "source_file"),
            )
        };
        let Some(target) = target else {
            continue;
        };
        let caller = text(call, "caller_nid");
        if caller.is_empty()
            || caller == target
            || !known.insert((caller.clone(), target.clone(), "calls".into()))
        {
            continue;
        }
        resolved.push(json!({"source":caller,"target":target,"relation":"calls","context":"call","confidence":"INFERRED","confidence_score":0.85,"source_file":get(call,"source_file",json!("")),"source_location":call["source_location"],"weight":1.0}));
    }
    resolved
}
pub fn bash_make_id(parts: &[String]) -> String {
    make_id(parts.iter().map(String::as_str))
}
pub fn file_node_id_for_path(path: &Path, root: &Path) -> Result<String> {
    let resolved = fsutil::resolve_missing(path).map_err(crate::Error::from)?;
    let root = fsutil::resolve_missing(root).map_err(crate::Error::from)?;
    match resolved.strip_prefix(root) {
        Ok(relative) => Ok(make_id([file_stem(relative).as_str()])),
        Err(_) => Ok(make_id([fsutil::path_string(path).as_str()])),
    }
}
/// `_context_file_nid` (Graphify 0.9.123, #5564): the file node id of a
/// context node's source file, relative paths taken as root-relative.
fn context_file_nid(source_file: &str, root: &Path) -> Result<String> {
    let path = Path::new(source_file);
    if !path.is_absolute() {
        return Ok(make_id([file_stem(path).as_str()]));
    }
    file_node_id_for_path(path, root)
}
/// `_resolve_bash_path` (Graphify 0.9.124, #5563): a `source` target
/// resolved, refusing a UNC spelling before any filesystem call and, with
/// `in_roots`, a path outside the scan root before and after resolution.
fn bash_path(
    raw: &Value,
    source_dir: &Path,
    safe_roots: &[PathBuf],
    resolved_root: &Path,
    in_roots: bool,
) -> Option<PathBuf> {
    let raw = raw.as_str().filter(|s| !strip(s).is_empty())?;
    let mut candidate = PathBuf::from(raw);
    if !candidate.is_absolute() {
        candidate = source_dir.join(candidate);
    }
    if !bash_probe_allowed(&candidate, None) {
        return None;
    }
    if in_roots
        && !safe_roots
            .iter()
            .any(|root| bash_probe_allowed(&candidate, Some(root.as_path())))
    {
        return None;
    }
    let resolved = fsutil::resolve_missing(&candidate).ok()?;
    if in_roots && !bash_probe_allowed(&resolved, Some(resolved_root)) {
        return None;
    }
    Some(resolved)
}
/// `_safe_to_probe`: never a UNC path; inside `root` (compared lexically,
/// no filesystem call) when one is given.
fn bash_probe_allowed(target: &Path, root: Option<&Path>) -> bool {
    if fsutil::is_unc_like(target) {
        return false;
    }
    let Some(root) = root else {
        return true;
    };
    let absolute = crate::detect_ignore::absolute_lexical(target);
    !fsutil::is_unc_like(&absolute) && fsutil::lexically_within(root, &absolute)
}
/// `_site_var_state`: the folders and blocked variables recorded at one
/// `source` line.
fn bash_site_state(entry: &Value) -> BashSite {
    let bases = entry
        .get("var_bases")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter(|(k, v)| !k.is_empty() && v.as_str().is_some_and(|v| !v.is_empty()))
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                .collect()
        })
        .unwrap_or_default();
    let blocked = entry
        .get("blocked_vars")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    (bases, blocked)
}
type BashSite = (BTreeMap<String, String>, HashSet<String>);
/// Execution order of a top-level `source` line: (line, byte offset).
type BashPos = (i64, i64);
/// What scripts load before their own `source` lines and what each file
/// leaves set once it has run (Graphify 0.9.127, #5574).
#[derive(Default)]
struct BashLoaded {
    /// Source file id -> (position, target id) of its top-level loads that
    /// always run.
    loads: HashMap<String, Vec<(BashPos, String)>>,
    /// File id -> the folders and blocked variables it leaves set.
    exported: HashMap<String, BashSite>,
}
/// `_bash_site_line`: the line of a source site (`"L12"` -> 12).
fn bash_site_line(entry: &Value) -> Option<i64> {
    let loc = entry.get("source_location")?.as_str()?;
    let digits = loc.strip_prefix('L')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}
/// `_bash_site_position`: execution order of a top-level source site. The
/// offset orders two sources on one line; an entry without one sorts first
/// on its line, so it is never taken as running before another site there.
fn bash_site_position(entry: &Value) -> Option<BashPos> {
    let line = bash_site_line(entry)?;
    let order = entry
        .get("source_order")
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    Some((line, order))
}
/// Whether a source site is a load that always runs at its position: at
/// the top level, not in a function body and not conditional.
fn bash_unconditional(entry: &Value) -> bool {
    !entry.get("in_function").is_some_and(truthy) && !entry.get("conditional").is_some_and(truthy)
}
/// `_bash_loaded_file_base` (Graphify 0.9.127, #5574): the folder a file
/// sourced earlier in the same script leaves in `var`. The last load that
/// runs before the site, on an earlier line or earlier on the same line,
/// and whose target sets or clears the variable decides it, as in bash.
/// Returns (decided, folder): decided is false when no earlier load touches
/// the variable; the folder is None when the deciding load clears it,
/// leaves it unknown, or disagrees with another load at the same position.
fn bash_loaded_file_base(
    var: &str,
    site: &Value,
    loads: &[(BashPos, String)],
    exported: &HashMap<String, BashSite>,
    identity: &mut dyn FnMut(&str) -> Option<PathBuf>,
) -> (bool, Option<PathBuf>) {
    let Some(site_pos) = bash_site_position(site) else {
        return (false, None);
    };
    let mut by_pos: BTreeMap<BashPos, Vec<&str>> = BTreeMap::new();
    for (pos, target) in loads {
        if *pos < site_pos {
            by_pos.entry(*pos).or_default().push(target);
        }
    }
    for targets in by_pos.values().rev() {
        let mut found: HashSet<Option<PathBuf>> = HashSet::new();
        for target in targets {
            let Some((bases, blocked)) = exported.get(*target) else {
                continue;
            };
            if let Some(base) = bases.get(var) {
                found.insert(identity(base));
            } else if blocked.contains(var) {
                found.insert(None);
            }
        }
        if !found.is_empty() {
            let only = if found.len() == 1 {
                found.into_iter().next().flatten()
            } else {
                None
            };
            return (true, only);
        }
    }
    (false, None)
}
/// Whether a line blocks `var`: it names it, or it records that every
/// variable is blocked ([`crate::extractors::bash::ALL_BLOCKED`]).
fn bash_blocks(blocked: &HashSet<String>, var: &str) -> bool {
    blocked.contains(var) || blocked.contains(crate::extractors::bash::ALL_BLOCKED)
}
/// Add a folder to the set a script may receive for a variable; a set of
/// two already leaves the line unbound, so it grows no further.
fn add_bash_folder(set: &mut HashSet<Option<PathBuf>>, value: Option<PathBuf>) -> bool {
    set.len() < 2 && set.insert(value)
}
/// The folders each script may receive for each variable (None: blocked).
type BashIncoming = HashMap<String, HashMap<String, HashSet<Option<PathBuf>>>>;
/// The lines loading each script: target id -> (loader id, the loader's
/// state at that line).
type BashActive<'a> = BTreeMap<String, Vec<(String, &'a BashSite)>>;
/// How [`propagate_bash_var_sources_with`] computes [`BashIncoming`] from
/// the active lines, the variables named and the folder a base text names.
type BashIncomingFn = for<'a, 'b> fn(
    &'b BashActive<'a>,
    &'b BTreeSet<String>,
    &'b mut dyn FnMut(&str) -> Option<PathBuf>,
) -> BashIncoming;
/// The folders each script may receive for each variable. Each variable's
/// folders flow from the lines that give or block it, then from loader to
/// target through lines that do neither, as a work list over an index of
/// the lines each script holds. A set stops at two folders: one more
/// cannot make it one again. A script no line reaches has no set.
fn bash_incoming(
    active: &BashActive<'_>,
    needed: &BTreeSet<String>,
    identity: &mut dyn FnMut(&str) -> Option<PathBuf>,
) -> BashIncoming {
    let mut onward: HashMap<&str, Vec<(&str, &BashSite)>> = HashMap::new();
    for (target, loaders) in active {
        for (loader, site) in loaders {
            onward
                .entry(loader.as_str())
                .or_default()
                .push((target.as_str(), *site));
        }
    }
    let mut incoming: BashIncoming = HashMap::new();
    for var in needed {
        let mut sets: HashMap<&str, HashSet<Option<PathBuf>>> = HashMap::new();
        let mut queue: VecDeque<&str> = VecDeque::new();
        for (target, loaders) in active {
            for (_, (bases, blocked)) in loaders {
                let value = if let Some(base) = bases.get(var) {
                    identity(base.as_str())
                } else if bash_blocks(blocked, var) {
                    None
                } else {
                    continue;
                };
                if add_bash_folder(sets.entry(target.as_str()).or_default(), value) {
                    queue.push_back(target.as_str());
                }
            }
        }
        while let Some(loader) = queue.pop_front() {
            let Some(lines) = onward.get(loader) else {
                continue;
            };
            let from = sets.get(loader).cloned().unwrap_or_default();
            for (target, (bases, blocked)) in lines {
                if bases.contains_key(var) || bash_blocks(blocked, var) {
                    continue;
                }
                let set = sets.entry(*target).or_default();
                let mut grew = false;
                for value in &from {
                    grew |= add_bash_folder(set, value.clone());
                }
                if grew {
                    queue.push_back(*target);
                }
            }
        }
        for (target, set) in sets {
            incoming
                .entry(target.to_string())
                .or_default()
                .insert(var.clone(), set);
        }
    }
    incoming
}
/// A file sourcing another: (source id, target id, the `bash_sources`
/// entry, the source file's path, whether it is a script-dir guess a
/// `bash_var_sources` entry also names).
type BashSourceItem<'a> = (String, String, &'a Value, String, bool);
/// `_propagate_bash_var_sources` (Graphify 0.9.124, #5563): bind each
/// `source "$VAR/..."` line of a script that does not set VAR through the
/// folder every script loading it gives VAR, directly or through the
/// scripts loading those, to a fixed point. Two different folders, a
/// blocked or unsafe one, or none leave the line unbound. Returns the
/// bound targets and the script-dir guesses they replace.
#[allow(clippy::type_complexity)]
fn propagate_bash_var_sources(
    var_sources: &BTreeMap<String, Vec<&Value>>,
    concrete: &[(String, String, String, BashSite)],
    fallback_for_entry: &BTreeMap<(String, usize), String>,
    safe_roots: &[PathBuf],
    resolved_root: &Path,
    ids: &HashMap<PathBuf, String>,
    loaded: &BashLoaded,
) -> (
    BTreeMap<(String, usize), String>,
    HashSet<(String, String, String)>,
) {
    propagate_bash_var_sources_with(
        var_sources,
        concrete,
        fallback_for_entry,
        safe_roots,
        resolved_root,
        ids,
        loaded,
        bash_incoming,
    )
}
/// [`propagate_bash_var_sources`] with the way [`BashIncoming`] is
/// computed given (tests compare it with the earlier fixed-point sweep).
#[allow(clippy::type_complexity)]
#[allow(clippy::too_many_arguments)]
fn propagate_bash_var_sources_with(
    var_sources: &BTreeMap<String, Vec<&Value>>,
    concrete: &[(String, String, String, BashSite)],
    fallback_for_entry: &BTreeMap<(String, usize), String>,
    safe_roots: &[PathBuf],
    resolved_root: &Path,
    ids: &HashMap<PathBuf, String>,
    loaded: &BashLoaded,
    incoming_for: BashIncomingFn,
) -> (
    BTreeMap<(String, usize), String>,
    HashSet<(String, String, String)>,
) {
    let var_states: HashMap<(String, usize), BashSite> = var_sources
        .iter()
        .flat_map(|(source, items)| {
            items
                .iter()
                .enumerate()
                .map(move |(i, vs)| ((source.clone(), i), bash_site_state(vs)))
        })
        .collect();
    let needed: BTreeSet<String> = var_sources
        .values()
        .flatten()
        .filter_map(|vs| vs["var_name"].as_str().filter(|s| !s.is_empty()))
        .map(str::to_string)
        .collect();
    let mut resolved: BTreeMap<(String, usize), String> = BTreeMap::new();
    let any_bases = concrete.iter().any(|(_, _, _, (b, _))| !b.is_empty())
        || var_states.values().any(|(b, _)| !b.is_empty());
    // A variable a site leaves unset can come from the scripts that source
    // its file (#5563) or, taking precedence since it runs later, from a
    // file its own script sourced earlier at top level (#5574).
    if !needed.is_empty() && (!loaded.exported.is_empty() || any_bases) {
        let mut identities: HashMap<String, Option<PathBuf>> = HashMap::new();
        for _ in 0..ids.len().max(1) + 2 {
            let mut active: BashActive<'_> = BTreeMap::new();
            for (source, target, _, site) in concrete {
                if source != target {
                    active
                        .entry(target.clone())
                        .or_default()
                        .push((source.clone(), site));
                }
            }
            for (key, target) in &resolved {
                if key.0 != *target {
                    active
                        .entry(target.clone())
                        .or_default()
                        .push((key.0.clone(), &var_states[key]));
                }
            }
            for (key, fallback) in fallback_for_entry {
                if !resolved.contains_key(key) && key.0 != *fallback {
                    active
                        .entry(fallback.clone())
                        .or_default()
                        .push((key.0.clone(), &var_states[key]));
                }
            }
            let mut identity = |base: &str| {
                identities
                    .entry(base.to_string())
                    .or_insert_with(|| bash_base_identity(base, safe_roots, resolved_root))
                    .clone()
            };
            let incoming = incoming_for(&active, &needed, &mut identity);
            let mut next: BTreeMap<(String, usize), String> = BTreeMap::new();
            for (source, items) in var_sources {
                for (i, vs) in items.iter().enumerate() {
                    let Some(var) = vs["var_name"].as_str().filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    let (bases, blocked) = &var_states[&(source.clone(), i)];
                    if bases.contains_key(var) || bash_blocks(blocked, var) {
                        continue;
                    }
                    let mut loads = loaded.loads.get(source).cloned().unwrap_or_default();
                    for ((r_source, r_index), r_target) in &resolved {
                        let r_vs = var_sources[r_source][*r_index];
                        if r_source == source
                            && r_target != source
                            && bash_unconditional(r_vs)
                            && let Some(pos) = bash_site_position(r_vs)
                        {
                            loads.push((pos, r_target.clone()));
                        }
                    }
                    let (decided, loaded_base) =
                        bash_loaded_file_base(var, vs, &loads, &loaded.exported, &mut identity);
                    let decided_set: HashSet<Option<PathBuf>>;
                    let candidates = if decided {
                        decided_set = HashSet::from([loaded_base]);
                        &decided_set
                    } else {
                        match incoming.get(source).and_then(|vars| vars.get(var)) {
                            Some(candidates) => candidates,
                            None => continue,
                        }
                    };
                    if candidates.len() == 1
                        && let Some(Some(base)) = candidates.iter().next()
                        && let Some(target) =
                            bash_var_source_target(vs, base, safe_roots, resolved_root, ids)
                    {
                        next.insert((source.clone(), i), target);
                    }
                }
            }
            if next == resolved {
                break;
            }
            resolved = next;
        }
    }
    let mut drop = HashSet::new();
    if !fallback_for_entry.is_empty() && !resolved.is_empty() {
        let always = concrete
            .iter()
            .map(|(s, t, loc, _)| (s.clone(), t.clone(), loc.clone()))
            .collect::<HashSet<_>>();
        let mut superseded = HashSet::new();
        let mut surviving = HashSet::new();
        for (key, fallback) in fallback_for_entry {
            let loc = var_sources[&key.0][key.1]["source_location"]
                .as_str()
                .unwrap_or("")
                .to_string();
            let triple = (key.0.clone(), fallback.clone(), loc);
            if resolved.get(key).is_some_and(|target| target != fallback) {
                superseded.insert(triple);
            } else {
                surviving.insert(triple);
            }
        }
        drop = superseded
            .into_iter()
            .filter(|t| !always.contains(t) && !surviving.contains(t))
            .collect();
    }
    (resolved, drop)
}
/// `_safe_bash_base_identity`: the resolved folder a caller's `var_bases`
/// text names, when it is not a UNC path and stays in the scan root.
fn bash_base_identity(base: &str, safe_roots: &[PathBuf], resolved_root: &Path) -> Option<PathBuf> {
    if !bash_probe_allowed(Path::new(base), None) {
        return None;
    }
    let normal = Value::String(paths::normpath(base));
    bash_path(&normal, resolved_root, safe_roots, resolved_root, true)
}
/// `_resolve_bash_var_source_target`: the file id one `bash_var_sources`
/// entry names below a caller's folder.
fn bash_var_source_target(
    entry: &Value,
    base: &Path,
    safe_roots: &[PathBuf],
    resolved_root: &Path,
    ids: &HashMap<PathBuf, String>,
) -> Option<String> {
    let suffix = entry["suffix"]
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains('$'))?;
    let dirname = truthy(&entry["dirname"]);
    if (dirname && suffix.split('/').any(|p| p == "..")) || !bash_probe_allowed(base, None) {
        return None;
    }
    let base_parent = base.parent().unwrap_or(base).to_path_buf();
    let effective = if dirname {
        base_parent.clone()
    } else {
        base.to_path_buf()
    };
    let candidate = paths::normpath(&fsutil::path_string(&effective.join(suffix)));
    let ceiling = if dirname { effective } else { base_parent };
    if !crate::extractors::bash::within_tree(&ceiling, Path::new(&candidate)) {
        return None;
    }
    let resolved = bash_path(
        &Value::String(candidate),
        resolved_root,
        safe_roots,
        resolved_root,
        true,
    )?;
    ids.get(&resolved).cloned()
}
pub fn resolve_bash_source_edges(
    per_file: &[Value],
    paths: &[PathBuf],
    root: &Path,
    edges: &[Value],
) -> Result<Vec<Value>> {
    let mut edges = edges.to_vec();
    resolve_bash_source_edges_with(per_file, paths, root, &mut edges, &[], &[])
}
/// `resolve_bash_source_edges` with the incremental resolution context
/// (Graphify 0.9.123, #5564): context Bash functions and `imports_from`
/// edges join the fresh ones. A call resolves through the files its file
/// sources directly (EXTRACTED), then the files it reaches transitively
/// (EXTRACTED), then the pool of an entry script that sources it
/// (INFERRED, 0.85); more than one match at a tier leaves it unresolved.
///
/// A `source "$VAR/..."` line of a script that does not set VAR is bound
/// through the folder its callers give VAR (Graphify 0.9.124, #5563,
/// INFERRED 0.85); the script-dir guess the extractor made for that line
/// is then removed from `edges` when it named another file. Every path is
/// refused in a UNC spelling before it is resolved; a caller's folder must
/// stay inside the scan root.
pub fn resolve_bash_source_edges_with(
    per_file: &[Value],
    paths: &[PathBuf],
    root: &Path,
    edges: &mut Vec<Value>,
    context_nodes: &[Value],
    context_edges: &[Value],
) -> Result<Vec<Value>> {
    let resolved_root = fsutil::resolve_missing(root).map_err(crate::Error::from)?;
    let absolute_root = crate::detect_ignore::absolute_lexical(root);
    let safe_roots = if absolute_root == resolved_root {
        vec![resolved_root.clone()]
    } else {
        vec![absolute_root, resolved_root.clone()]
    };
    let paths: Vec<PathBuf> = paths
        .iter()
        .map(|path| fsutil::resolve_missing(path).map_err(crate::Error::from))
        .collect::<Result<_>>()?;
    let ids: HashMap<PathBuf, String> = paths
        .iter()
        .map(|path| file_node_id_for_path(path, root).map(|id| (path.clone(), id)))
        .collect::<Result<_>>()?;
    let path_by_id: HashMap<&String, &PathBuf> = ids.iter().map(|(p, id)| (id, p)).collect();
    let mut functions: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut var_sources: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    let mut fallback_for_entry: BTreeMap<(String, usize), String> = BTreeMap::new();
    let mut fallback_counts: HashMap<(String, String, String), usize> = HashMap::new();
    let mut exported: HashMap<String, BashSite> = HashMap::new();
    for (result, path) in per_file.iter().zip(&paths) {
        let file_id = &ids[path];
        if let Some(state) = result.get("bash_exported_vars").filter(|v| v.is_object()) {
            let (bases, blocked) = bash_site_state(state);
            if !bases.is_empty() || !blocked.is_empty() {
                exported.insert(file_id.clone(), (bases, blocked));
            }
        }
        for vs in result
            .get("bash_var_sources")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|v| v.is_object())
        {
            if vs["var_name"].as_str().is_none_or(str::is_empty)
                || vs["suffix"].as_str().is_none_or(str::is_empty)
            {
                continue;
            }
            let list = var_sources.entry(file_id.clone()).or_default();
            let index = list.len();
            list.push(vs);
            let fallback = bash_path(
                &vs["fallback_target_path"],
                path.parent().unwrap_or(Path::new(".")),
                &safe_roots,
                &resolved_root,
                true,
            )
            .and_then(|p| ids.get(&p).cloned());
            if let Some(fallback) = fallback {
                let loc = vs["source_location"].as_str().unwrap_or("").to_string();
                *fallback_counts
                    .entry((file_id.clone(), fallback.clone(), loc))
                    .or_default() += 1;
                fallback_for_entry.insert((file_id.clone(), index), fallback);
            }
        }
        for node in result
            .get("nodes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|v| v.is_object())
        {
            if node
                .get("metadata")
                .and_then(Value::as_object)
                .and_then(|map| map.get("kind"))
                .and_then(Value::as_str)
                != Some("bash_function")
            {
                continue;
            }
            let label = text(node, "label");
            let name = strip(label.strip_suffix("()").unwrap_or(&label));
            if !name.is_empty() && truthy(&node["id"]) {
                functions
                    .entry(ids[path].clone())
                    .or_default()
                    .insert(name.into(), text(node, "id"));
            }
        }
    }
    let mut bash_file_ids = ids.values().cloned().collect::<HashSet<_>>();
    for node in context_nodes.iter().filter(|v| v.is_object()) {
        let Some(metadata) = node.get("metadata").and_then(Value::as_object) else {
            continue;
        };
        if metadata.get("language").and_then(Value::as_str) != Some("bash") {
            continue;
        }
        let kind = metadata.get("kind").and_then(Value::as_str);
        if kind == Some("file") && truthy(&node["id"]) {
            bash_file_ids.insert(text(node, "id"));
            continue;
        }
        if kind != Some("bash_function") {
            continue;
        }
        let Some(source_file) = node["source_file"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let label = text(node, "label");
        let name = strip(label.strip_suffix("()").unwrap_or(&label));
        if name.is_empty() || !truthy(&node["id"]) {
            continue;
        }
        let file_id = context_file_nid(source_file, root)?;
        bash_file_ids.insert(file_id.clone());
        functions
            .entry(file_id)
            .or_default()
            .entry(name.into())
            .or_insert_with(|| text(node, "id"));
    }
    let mut sourced: HashMap<String, HashSet<String>> = HashMap::new();
    for edge in context_edges.iter().filter(|v| v.is_object()) {
        if edge["relation"].as_str() != Some("imports_from")
            || !truthy(&edge["source"])
            || !truthy(&edge["target"])
        {
            continue;
        }
        let (source, target) = (text(edge, "source"), text(edge, "target"));
        if bash_file_ids.contains(&source) || bash_file_ids.contains(&target) {
            sourced.entry(source).or_default().insert(target);
        }
    }
    let mut resolved = Vec::new();
    // Only (source, target, relation) triples this resolver may emit are ever
    // looked up: a Bash file sourcing another, or a Bash call. Index just the
    // existing edges that could equal one (same source text and relation)
    // instead of every edge of the corpus.
    let mut sources = ids.values().cloned().collect::<HashSet<_>>();
    for result in per_file {
        for call in result
            .get("raw_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|v| v.is_object())
        {
            if call["language"].as_str() == Some("bash") && truthy(&call["caller_nid"]) {
                sources.insert(text(call, "caller_nid"));
            }
        }
    }
    let mut items: Vec<BashSourceItem<'_>> = vec![];
    for (result, path) in per_file.iter().zip(&paths) {
        let source_id = &ids[path];
        for source in result
            .get("bash_sources")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|v| v.is_object())
        {
            // Relative paths resolve against the source file's folder.
            let Some(target) = bash_path(
                &source["target_path"],
                path.parent().unwrap_or(Path::new(".")),
                &safe_roots,
                &resolved_root,
                false,
            ) else {
                continue;
            };
            let Some(target_id) = ids.get(target.as_path()) else {
                continue;
            };
            let loc = source["source_location"].as_str().unwrap_or("").to_string();
            let key = (source_id.clone(), target_id.clone(), loc);
            let guess = match fallback_counts.get_mut(&key) {
                Some(count) if *count > 0 => {
                    *count -= 1;
                    true
                }
                _ => false,
            };
            items.push((
                source_id.clone(),
                target_id.clone(),
                source,
                fsutil::path_string(path),
                guess,
            ));
        }
    }
    let mut var_targets = BTreeMap::new();
    let mut superseded = HashSet::new();
    if !var_sources.is_empty() {
        let concrete = items
            .iter()
            .filter(|item| !item.4)
            .map(|(s, t, entry, _, _)| {
                (
                    s.clone(),
                    t.clone(),
                    entry["source_location"].as_str().unwrap_or("").to_string(),
                    bash_site_state(entry),
                )
            })
            .collect::<Vec<_>>();
        let mut loaded = BashLoaded {
            exported,
            ..Default::default()
        };
        for (source, target, entry, _, guess) in &items {
            if !*guess
                && source != target
                && bash_unconditional(entry)
                && let Some(pos) = bash_site_position(entry)
            {
                loaded
                    .loads
                    .entry(source.clone())
                    .or_default()
                    .push((pos, target.clone()));
            }
        }
        (var_targets, superseded) = propagate_bash_var_sources(
            &var_sources,
            &concrete,
            &fallback_for_entry,
            &safe_roots,
            &resolved_root,
            &ids,
            &loaded,
        );
    }
    if !superseded.is_empty() {
        edges.retain(|e| {
            !(e["relation"].as_str() == Some("imports_from")
                && superseded.contains(&(
                    text(e, "source"),
                    text(e, "target"),
                    text(e, "source_location"),
                )))
        });
    }
    let mut existing = edges
        .iter()
        .filter(|edge| truthy(&edge["source"]) && truthy(&edge["target"]))
        .filter(|edge| {
            matches!(edge["relation"].as_str(), Some("imports_from" | "calls"))
                && sources.contains(&text(edge, "source"))
        })
        .map(|edge| {
            (
                text(edge, "source"),
                text(edge, "target"),
                text(edge, "relation"),
            )
        })
        .collect::<HashSet<_>>();
    let mut emit_import = |source: &String,
                           target: &String,
                           file: Value,
                           loc: Value,
                           confidence: &str,
                           score: f64| {
        sourced
            .entry(source.clone())
            .or_default()
            .insert(target.clone());
        if existing.insert((source.clone(), target.clone(), "imports_from".into())) {
            resolved.push(json!({"source":source,"target":target,"relation":"imports_from","context":"import","confidence":confidence,"confidence_score":score,
                "source_file":file,"source_location":loc,"weight":1.0}));
        }
    };
    for (source, target, entry, path, guess) in &items {
        let loc = entry["source_location"].as_str().unwrap_or("").to_string();
        if *guess && superseded.contains(&(source.clone(), target.clone(), loc.clone())) {
            continue;
        }
        emit_import(
            source,
            target,
            get(entry, "source_file", json!(path)),
            json!(loc),
            "EXTRACTED",
            1.0,
        );
    }
    for ((source, index), target) in &var_targets {
        let vs = var_sources[source][*index];
        let fallback_file = path_by_id
            .get(source)
            .map(|p| fsutil::path_string(p))
            .unwrap_or_default();
        emit_import(
            source,
            target,
            get(vs, "source_file", json!(fallback_file)),
            get(vs, "source_location", json!("")),
            "INFERRED",
            0.85,
        );
    }
    let transitive_loads = |start: &str| {
        let mut seen = HashSet::new();
        let mut stack = sourced
            .get(start)
            .into_iter()
            .flatten()
            .cloned()
            .collect::<Vec<_>>();
        while let Some(file) = stack.pop() {
            if file == start || !seen.insert(file.clone()) {
                continue;
            }
            stack.extend(sourced.get(&file).into_iter().flatten().cloned());
        }
        seen
    };
    let all_targets = sourced.values().flatten().cloned().collect::<HashSet<_>>();
    let mut entry_roots = sourced
        .iter()
        .filter(|(file, targets)| !targets.is_empty() && !all_targets.contains(*file))
        .map(|(file, _)| file.clone())
        .collect::<Vec<_>>();
    entry_roots.sort();
    let mut pools_for_file: HashMap<String, Vec<Vec<String>>> = HashMap::new();
    for entry in &entry_roots {
        let mut pool = transitive_loads(entry).into_iter().collect::<Vec<_>>();
        pool.sort();
        for member in &pool {
            pools_for_file
                .entry(member.clone())
                .or_default()
                .push(pool.clone());
        }
    }
    let matches_in = |files: &[String], callee: &str| {
        files
            .iter()
            .filter_map(|file| functions.get(file).and_then(|map| map.get(callee)))
            .cloned()
            .collect::<Vec<_>>()
    };
    for (result, path) in per_file.iter().zip(&paths) {
        let caller_file = &ids[path];
        let mut direct = sourced
            .get(caller_file)
            .into_iter()
            .flatten()
            .cloned()
            .collect::<Vec<_>>();
        direct.sort();
        let own_reach = transitive_loads(caller_file);
        let mut transitive_only = own_reach
            .iter()
            .filter(|file| !direct.contains(file))
            .cloned()
            .collect::<Vec<_>>();
        transitive_only.sort();
        let member_pools = pools_for_file
            .get(caller_file)
            .map(Vec::as_slice)
            .unwrap_or_default();
        if own_reach.is_empty() && member_pools.is_empty() {
            continue;
        }
        for call in result
            .get("raw_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|v| v.is_object())
        {
            if call["language"].as_str() != Some("bash") {
                continue;
            }
            let Some(callee) = call["callee"].as_str().filter(|c| !c.is_empty()) else {
                continue;
            };
            if !truthy(&call["caller_nid"]) {
                continue;
            }
            let caller = text(call, "caller_nid");
            let mut emit = |target: &String, confidence: &str, score: f64| {
                if existing.insert((caller.clone(), target.clone(), "calls".into())) {
                    resolved.push(json!({"source":caller,"target":target,"relation":"calls","context":"call","confidence":confidence,"confidence_score":score,"source_file":get(call,"source_file",json!(fsutil::path_string(path))),"source_location":get(call,"source_location",json!("")),"weight":1.0}));
                }
            };
            let direct_matches = matches_in(&direct, callee);
            if direct_matches.len() > 1 {
                continue;
            }
            if let [target] = direct_matches.as_slice() {
                emit(target, "EXTRACTED", 1.0);
                continue;
            }
            if !transitive_only.is_empty() {
                let transitive = matches_in(&transitive_only, callee);
                if transitive.len() > 1 {
                    continue;
                }
                if let [target] = transitive.as_slice() {
                    emit(target, "EXTRACTED", 1.0);
                    continue;
                }
            }
            for pool in member_pools {
                if let [target] = matches_in(pool, callee).as_slice() {
                    emit(target, "INFERRED", 0.85);
                }
            }
        }
    }
    Ok(resolved)
}
pub fn dispatch(request: &Value) -> Result<Value> {
    let list = |field: &str| {
        request[field]
            .as_array()
            .ok_or_else(|| format!("Expected {field}"))
    };
    match request["operation"].as_str().unwrap_or("") {
        "symbols.normalize" => Ok(json!(normalise_callable_label(
            request["label"].as_str().ok_or("Expected label")?
        ))),
        "symbols.resolvable" => Ok(json!(node_is_resolvable_symbol(&request["node"]))),
        "symbols.labels" => Ok(json!(build_label_index(
            list("nodes")?,
            request["edges"].as_array().map(Vec::as_slice)
        ))),
        "symbols.pairs" => {
            let mut pairs: Vec<_> = existing_edge_pairs(list("edges")?).into_iter().collect();
            pairs.sort();
            Ok(json!(pairs))
        }
        "symbols.raw_calls" => Ok(json!(iter_raw_calls(list("per_file")?))),
        "symbols.imports" => Ok(json!(parse_python_import_aliases(Path::new(
            request["path"].as_str().ok_or("Expected path")?
        )))),
        "symbols.python_index" => Ok(json!(
            build_python_symbol_index(list("nodes")?)
                .into_iter()
                .collect::<Vec<_>>()
        )),
        "symbols.unique" => {
            let entries: Vec<((String, String), Vec<String>)> =
                serde_json::from_value(request["index"].clone()).map_err(crate::Error::from)?;
            let imported: ImportedSymbol =
                serde_json::from_value(request["imported"].clone()).map_err(crate::Error::from)?;
            Ok(json!(find_unique_python_symbol(
                &entries.into_iter().collect(),
                &imported
            )))
        }
        "symbols.cross_calls" => Ok(json!(resolve_cross_file_raw_calls(
            list("per_file")?,
            list("nodes")?,
            list("edges")?
        ))),
        "symbols.import_calls" => {
            let paths: Vec<PathBuf> =
                serde_json::from_value(request["paths"].clone()).map_err(|_| "Expected paths")?;
            if let Some(supplied) = request.get("aliases_by_file") {
                let aliases: BTreeMap<String, BTreeMap<String, ImportedSymbol>> =
                    serde_json::from_value(supplied.clone()).map_err(crate::Error::from)?;
                return Ok(json!(resolve_python_import_guided_calls_with(
                    list("per_file")?,
                    &paths,
                    list("nodes")?,
                    list("edges")?,
                    |path| aliases
                        .get(&fsutil::path_string(path))
                        .cloned()
                        .unwrap_or_default()
                )));
            }
            Ok(json!(resolve_python_import_guided_calls(
                list("per_file")?,
                &paths,
                list("nodes")?,
                list("edges")?
            )))
        }
        "symbols.bash_edges" => {
            let paths: Vec<PathBuf> =
                serde_json::from_value(request["paths"].clone()).map_err(|_| "Expected paths")?;
            Ok(json!(resolve_bash_source_edges(
                list("per_file")?,
                &paths,
                Path::new(request["root"].as_str().ok_or("Expected root")?),
                list("edges")?
            )?))
        }
        "symbols.bash_id" => {
            let parts: Vec<String> =
                serde_json::from_value(request["parts"].clone()).map_err(|_| "Expected parts")?;
            Ok(json!(bash_make_id(&parts)))
        }
        _ => Err("Unknown symbols operation".into()),
    }
}
#[cfg(test)]
mod bash_propagation_tests;
