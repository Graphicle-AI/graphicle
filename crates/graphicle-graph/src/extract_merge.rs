// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extract.py
//! Corpus normalization, collision-safe merges, and import alias repair.
use crate::{
    build::truthy,
    extract::per_file::PerFile,
    extractors::{
        base::{file_stem, is_language_builtin, make_id},
        csharp::{is_cs_file, is_dotnet_source_file},
        resolution::{is_python_stdlib_module, is_type_like_definition, resolved, s},
        resolution_paths::is_python_package_dir,
    },
    python_compat::string,
    rcfile::effective_suffix,
    resolver_registry::{Rec, rs},
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::LazyLock,
};
pub static CONSTANTS: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("assets/extract/constants.json")).unwrap());
/// `_lang_family`: the interop family of the file's language, by its
/// effective suffix (a `.graphiclerc` declaration counts, #2961).
pub fn family(source: &str) -> Option<&'static str> {
    if source.is_empty() {
        return None;
    }
    CONSTANTS["_LANG_FAMILY_BY_EXT"][effective_suffix(source).to_lowercase()].as_str()
}
/// `_lang_is_case_insensitive`, by the effective suffix.
pub fn case_insensitive(source: &str) -> bool {
    if source.is_empty() {
        return false;
    }
    let ext = effective_suffix(source).to_lowercase();
    CONSTANTS["_CASE_INSENSITIVE_EXTS"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == &ext)
}
/// `re.sub(r"[^a-zA-Z0-9]+", "", label)`, the member resolvers' key.
pub fn label_key(label: &str, fold: bool) -> String {
    let key = label
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>();
    if fold { key.to_lowercase() } else { key }
}
/// `_node_label_key`: the stub-rewire key. Underscores are identifier
/// characters, so a private `_Response` never shares a key with `Response`
/// (#4269); only call/generic punctuation and whitespace drop out.
pub fn node_label_key(label: &str, fold: bool) -> String {
    let key = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect::<String>();
    if fold { key.to_lowercase() } else { key }
}
/// Python's `value == 1` for a JSON scalar (`True` and `1.0` included).
fn equals_one(value: &Value) -> bool {
    *value == Value::Bool(true) || value.as_f64() == Some(1.0)
}
pub fn top_function(n: &Value) -> bool {
    let l = s(n, "label").trim();
    s(n, "file_type") == "code" && l.ends_with(')') && !l.starts_with('.') && !l.contains('.')
}
pub fn file_node_id(p: &Path) -> String {
    make_id([file_stem(p).as_str()])
}
pub fn remap_edges(edges: &mut [Value], mapping: &BTreeMap<String, String>) {
    for e in edges {
        for key in ["source", "target"] {
            if let Some(id) = mapping.get(s(e, key)) {
                e[key] = json!(id);
            }
        }
    }
}
pub fn remap_objc_fields<P: PerFile>(per: &mut [P], mapping: &BTreeMap<String, String>) {
    for r in per {
        if let Some(tables) = r.at("objc_field_types")["tables"].as_object() {
            let new = tables
                .iter()
                .map(|(k, v)| (mapping.get(k).unwrap_or(k).clone(), v.clone()))
                .collect::<serde_json::Map<_, _>>();
            r.key_mut("objc_field_types").expect("read just above")["tables"] = json!(new);
        }
    }
}
pub fn canonicalize_namespaces(nodes: &mut Vec<Value>, edges: &mut [Value]) {
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, n) in nodes.iter().enumerate() {
        if s(n, "type") == "namespace" && n["label"].is_string() {
            groups.entry(s(n, "label").into()).or_default().push(i);
        }
    }
    let mut drops = BTreeSet::new();
    let mut remap = BTreeMap::new();
    for group in groups.values_mut().filter(|g| g.len() > 1) {
        group.sort_by_key(|i| {
            (
                s(&nodes[*i], "source_file"),
                s(&nodes[*i], "source_location"),
                s(&nodes[*i], "id"),
            )
        });
        for i in &group[1..] {
            drops.insert(*i);
            remap.insert(
                s(&nodes[*i], "id").to_string(),
                s(&nodes[group[0]], "id").to_string(),
            );
        }
    }
    remap_edges(edges, &remap);
    let mut i = 0;
    nodes.retain(|_| {
        let keep = !drops.contains(&i);
        i += 1;
        keep
    });
}
/// `_namespace_src_module_parts` (Graphify 0.9.101): the module path of a
/// file in a PEP 420 namespace package under a `src/` root, the parts after
/// the nearest `src` directory, when the module sits at least one directory
/// below it and its top is no stdlib module name (#4261).
fn namespace_src_module_parts<'a, 'p>(
    parts: &'a [std::path::Component<'p>],
) -> Option<&'a [std::path::Component<'p>]> {
    let dirs = &parts[..parts.len().saturating_sub(1)];
    let src = dirs.iter().rposition(|c| c.as_os_str() == "src")?;
    let after = &parts[src + 1..];
    (after.len() >= 2 && !is_python_stdlib_module(&after[0].as_os_str().to_string_lossy()))
        .then_some(after)
}
/// `_is_yaml_source`: whether a node comes from a YAML file, whose keys the
/// YAML extractor emits.
fn is_yaml_source(source_file: &str) -> bool {
    !source_file.is_empty()
        && matches!(
            effective_suffix(source_file).to_lowercase().as_str(),
            ".yaml" | ".yml"
        )
}
/// `_rewire_unique_stub_nodes`: map each sourceless stub to the unique real
/// definition with its label, rewire the edges, and drop the stubs no edge
/// names any more.
pub fn rewire_unique_stubs(nodes: &mut Vec<Value>, edges: &mut [Value]) {
    rewire_unique_stubs_with(nodes, &[], edges, None, &PythonOrigins::default());
}
/// [`rewire_unique_stubs`] over `nodes` followed by `lent` candidates that
/// are never kept: the unchanged files' nodes of an incremental build, and
/// a stub for each Rust `use` of this crate whose name nothing declares
/// (#4439). `nodes` keeps exactly what the rewire over the whole view keeps.
/// `root` bounds the walk up to a Rust file's `Cargo.toml` (Graphify 0.9.96,
/// #4699). `python` says which names of a Python annotation come from a
/// module the scan does not hold.
pub fn rewire_unique_stubs_with(
    nodes: &mut Vec<Value>,
    lent: &[&Value],
    edges: &mut [Value],
    root: Option<&Path>,
    python: &PythonOrigins,
) {
    let map = rewire_unique_stub_edges_with(nodes, lent, edges, root, python);
    if map.is_empty() {
        return;
    }
    let refs = edges
        .iter()
        .flat_map(|e| [s(e, "source"), s(e, "target")])
        .collect::<FxHashSet<_>>();
    nodes.retain(|n| !map.contains_key(s(n, "id")) || refs.contains(s(n, "id")));
}
/// The edge half of [`rewire_unique_stubs`]: `nodes` stay as they are (the
/// Python member resolver runs it on copies of the `inherits` edges). Returns
/// the stub -> definition map.
pub fn rewire_unique_stub_edges(nodes: &[Value], edges: &mut [Value]) -> FxHashMap<String, String> {
    rewire_unique_stub_edges_with(nodes, &[], edges, None, &PythonOrigins::default())
}
/// Where the names of Python annotations come from (Graphify 0.9.133, #6176).
#[derive(Default)]
pub struct PythonOrigins {
    /// By resolved importing file: the names a module-level import takes from
    /// a module its file cannot resolve.
    pub unresolved: FxHashMap<PathBuf, BTreeMap<String, String>>,
    /// Every scanned file an absolute module id answers to.
    pub module_files: crate::extract_python::ModuleFiles,
}
impl PythonOrigins {
    /// The one scanned file that answers to `module`.
    fn file_of(&self, module: &str) -> Option<&str> {
        let files = self.module_files.get(&make_id([module]))?;
        let mut files = files.iter();
        files
            .next()
            .filter(|_| files.next().is_none())
            .map(String::as_str)
    }
}
/// The crate each Rust file belongs to (Graphify 0.9.96, #4699): the
/// package name of its nearest `Cargo.toml`, looking no higher than the scan
/// root. A file under none has no crate.
struct RustCrates {
    root: Option<PathBuf>,
    by_dir: std::cell::RefCell<FxHashMap<PathBuf, Option<String>>>,
}
impl RustCrates {
    fn of(&self, source_file: &str) -> Option<String> {
        if source_file.is_empty() {
            return None;
        }
        let mut path = PathBuf::from(source_file);
        if !path.is_absolute()
            && let Some(root) = &self.root
        {
            path = root.join(path);
        }
        let mut directory = path.parent()?.to_path_buf();
        let mut walked = vec![];
        let mut found = None;
        loop {
            let cached = self.by_dir.borrow().get(&directory).cloned();
            if let Some(cached) = cached {
                found = cached;
                break;
            }
            walked.push(directory.clone());
            let manifest = directory.join("Cargo.toml");
            if crate::inputs::is_file(&manifest)
                && let Some(name) = crate::cargo_introspect::package_name(&manifest)
            {
                found = Some(name);
                break;
            }
            if self.root.as_deref() == Some(directory.as_path()) {
                break;
            }
            match directory.parent() {
                Some(parent) if parent != directory => directory = parent.to_path_buf(),
                _ => break,
            }
        }
        // Every directory below a hit shares its crate.
        let mut by_dir = self.by_dir.borrow_mut();
        for seen in walked {
            by_dir.insert(seen, found.clone());
        }
        found
    }
}
/// The Rust module-path import rewire (Graphify 0.9.121, #5398). A module
/// import's final segment is not a declaration label (the file node is
/// labelled `module.rs`), so the symbol-name rewire cannot reach it; module
/// paths of plain imports and grouped bindings (`_rust_use_module_path`) are
/// followed through `name.rs` / `name/mod.rs` files, each step only through
/// a module its parent file declares (`mod name;`).
struct RustModulePaths<'a, 'v> {
    nodes: &'a [&'v Value],
    crates: &'a RustCrates,
    root: Option<&'a Path>,
    declared: std::cell::RefCell<FxHashMap<PathBuf, std::rc::Rc<BTreeSet<String>>>>,
}
impl<'v> RustModulePaths<'_, 'v> {
    /// `_source_path`: a node's file, under the scan root when relative,
    /// resolved. A path that is refused resolution stays as written.
    fn source_path(&self, source_file: &str) -> PathBuf {
        let mut path = PathBuf::from(source_file);
        if !path.is_absolute()
            && let Some(root) = self.root
        {
            path = root.join(path);
        }
        Self::resolve(&path)
    }
    fn resolve(path: &Path) -> PathBuf {
        crate::extractors::resolution_paths::resolve_cached(path)
            .unwrap_or_else(|_| path.to_path_buf())
    }
    fn name_of(path: &Path) -> &str {
        path.file_name().and_then(|n| n.to_str()).unwrap_or("")
    }
    fn stem_of(path: &Path) -> &str {
        path.file_stem().and_then(|n| n.to_str()).unwrap_or("")
    }
    /// The directory a module file's own submodules live in.
    fn submodule_base(file: &Path, roots: &[&str]) -> PathBuf {
        let parent = file.parent().unwrap_or(Path::new(""));
        if roots.contains(&Self::name_of(file)) {
            parent.to_path_buf()
        } else {
            parent.join(Self::stem_of(file))
        }
    }
    /// `_module_file_nodes`: the file nodes of `directory/module.rs` and
    /// `directory/module/mod.rs`.
    fn module_file_nodes(&self, directory: &Path, module: &str) -> Vec<&'v Value> {
        let expected = [
            Self::resolve(&directory.join(format!("{module}.rs"))),
            Self::resolve(&directory.join(module).join("mod.rs")),
        ];
        self.nodes
            .iter()
            .copied()
            .filter(|node| {
                let source_file = s(node, "source_file");
                let path = Path::new(source_file);
                let named = if Self::name_of(path) == "mod.rs" {
                    path.parent().map(Self::name_of) == Some(module)
                } else {
                    Self::stem_of(path) == module
                };
                source_file.ends_with(".rs")
                    && named
                    && node.get("label").and_then(Value::as_str) == Some(Self::name_of(path))
                    && expected.contains(&self.source_path(source_file))
            })
            .collect()
    }
    /// `_declared_external_modules`: the `mod name;` items (no body) at the
    /// top of a Rust file, read once per file through the source reader.
    fn declared_external_modules(&self, path: &Path) -> std::rc::Rc<BTreeSet<String>> {
        let path = Self::resolve(path);
        if let Some(found) = self.declared.borrow().get(&path) {
            return found.clone();
        }
        let names = (|| {
            let source = crate::extractors::base::read_source_bytes(&path, false).ok()?;
            let source: &[u8] = &source;
            let mut parser = tree_sitter::Parser::new();
            parser
                .set_language(&tree_sitter_rust::LANGUAGE.into())
                .ok()?;
            let tree = crate::extractors::base::parse(&mut parser, source)?;
            let root = tree.root_node();
            let mut cursor = root.walk();
            let names = root
                .named_children(&mut cursor)
                .filter(|child| {
                    child.kind() == "mod_item" && child.child_by_field_name("body").is_none()
                })
                .filter_map(|child| child.child_by_field_name("name"))
                .map(|name| String::from_utf8_lossy(&source[name.byte_range()]).into_owned())
                .collect::<BTreeSet<_>>();
            Some(names)
        })()
        .unwrap_or_default();
        let names = std::rc::Rc::new(names);
        self.declared.borrow_mut().insert(path, names.clone());
        names
    }
    /// `_module_nodes_from`: follow a full module path from `parent_file`.
    fn module_nodes_from(
        &self,
        base: &Path,
        modules: &[String],
        parent_file: Option<PathBuf>,
    ) -> Vec<&'v Value> {
        let Some(mut parent_file) = parent_file else {
            return vec![];
        };
        if modules.is_empty() {
            let parent_file = Self::resolve(&parent_file);
            let name = Self::name_of(&parent_file);
            return self
                .nodes
                .iter()
                .copied()
                .filter(|node| {
                    self.source_path(s(node, "source_file")) == parent_file
                        && node.get("label").and_then(Value::as_str) == Some(name)
                })
                .collect();
        }
        self.walk(base.to_path_buf(), &mut parent_file, modules)
    }
    /// Each module in turn must be declared by the current file and found
    /// in exactly one file.
    fn walk(&self, mut base: PathBuf, file: &mut PathBuf, modules: &[String]) -> Vec<&'v Value> {
        let mut found = vec![];
        for (index, module) in modules.iter().enumerate() {
            if !self.declared_external_modules(file).contains(module) {
                return vec![];
            }
            found = self.module_file_nodes(&base, module);
            if found.len() != 1 {
                return vec![];
            }
            if index + 1 < modules.len() {
                *file = self.source_path(s(found[0], "source_file"));
                base = Self::submodule_base(file, &["mod.rs"]);
            }
        }
        found
    }
    /// `_super_parent_file`: the file of the module that contains `origin`'s.
    fn super_parent_file(&self, origin: &str, crate_lib: Option<&Path>) -> Option<PathBuf> {
        let source = self.source_path(origin);
        let crate_lib = crate_lib?;
        if source == crate_lib {
            return None;
        }
        let directory = source.parent()?;
        if Some(directory) == crate_lib.parent() {
            return Some(crate_lib.to_path_buf());
        }
        let containing = Self::name_of(directory);
        let parents =
            self.module_file_nodes(directory.parent().unwrap_or(Path::new("")), containing);
        (parents.len() == 1).then(|| self.source_path(s(parents[0], "source_file")))
    }
    /// `_lib_file_for_crate`: the one `lib.rs` of a crate.
    fn lib_file_for_crate(&self, krate: &str, origin: &str) -> Option<PathBuf> {
        let libs = self
            .nodes
            .iter()
            .filter(|node| {
                let source_file = s(node, "source_file");
                node.get("label").and_then(Value::as_str) == Some("lib.rs")
                    && source_file.ends_with(".rs")
                    && self.crates.of(source_file).as_deref() == Some(krate)
            })
            .map(|node| self.source_path(s(node, "source_file")))
            .collect::<Vec<_>>();
        if libs.len() == 1 {
            return libs.into_iter().next();
        }
        let own = self.source_path(origin);
        (Self::name_of(&own) == "lib.rs" && self.crates.of(origin).as_deref() == Some(krate))
            .then_some(own)
    }
    /// `_unmanifested_module_nodes`: with no Cargo.toml, resolve only modules
    /// declared along the module path of the `lib.rs` above `origin`.
    fn unmanifested_module_nodes(
        &self,
        origin: &str,
        modules: &[String],
        root_name: &str,
    ) -> Vec<&'v Value> {
        let source = self.source_path(origin);
        let Some(mut directory) = source.parent().map(Path::to_path_buf) else {
            return vec![];
        };
        let lib_path = loop {
            let candidate = directory.join("lib.rs");
            if crate::inputs::is_file(&candidate) {
                break Some(Self::resolve(&candidate));
            }
            if let Some(root) = self.root
                && Self::resolve(&directory) == Self::resolve(root)
            {
                break None;
            }
            match directory.parent() {
                Some(parent) if parent != directory => directory = parent.to_path_buf(),
                _ => break None,
            }
        };
        let Some(lib_path) = lib_path else {
            return vec![];
        };
        let (mut file, base) = match root_name {
            "super" => {
                let Some(file) = self.super_parent_file(origin, Some(&lib_path)) else {
                    return vec![];
                };
                let parent = source.parent().unwrap_or(Path::new(""));
                let base = if Self::name_of(&source) == "mod.rs" {
                    parent.parent().unwrap_or(Path::new("")).to_path_buf()
                } else {
                    parent.to_path_buf()
                };
                (file, base)
            }
            "self" => (
                source.clone(),
                Self::submodule_base(&source, &["lib.rs", "main.rs", "mod.rs"]),
            ),
            _ => (
                lib_path.clone(),
                lib_path.parent().unwrap_or(Path::new("")).to_path_buf(),
            ),
        };
        if modules.is_empty() {
            return self
                .nodes
                .iter()
                .copied()
                .filter(|node| self.source_path(s(node, "source_file")) == lib_path)
                .collect();
        }
        self.walk(base, &mut file, modules)
    }
    fn rewire(&self, edges: &mut [Value], workspace: &BTreeSet<String>) {
        for edge in edges.iter_mut() {
            let Some(info) = edge.get("_rust_use_module_path").and_then(Value::as_object) else {
                continue;
            };
            let root_name = info.get("root").map(string).unwrap_or_default();
            let Some(segments) = info
                .get("segments")
                .and_then(Value::as_array)
                .filter(|items| !items.is_empty())
                .and_then(|items| {
                    items
                        .iter()
                        .map(|v| v.as_str().map(str::to_owned))
                        .collect::<Option<Vec<_>>>()
                })
            else {
                continue;
            };
            if root_name.is_empty() || info.get("absolute").is_some_and(truthy) {
                continue;
            }
            let origin = s(edge, "source_file").to_owned();
            let own = if origin.ends_with(".rs") {
                self.crates.of(&origin)
            } else {
                None
            };
            let normalized_root = root_name.replace('-', "_");
            let mut modules = segments[1..].to_vec();
            let mut local_root = false;
            let target_crate = if matches!(root_name.as_str(), "crate" | "self" | "super") {
                match &own {
                    None => {
                        self.retarget(
                            edge,
                            self.unmanifested_module_nodes(&origin, &modules, &root_name),
                        );
                        continue;
                    }
                    Some(own) => own.clone(),
                }
            } else if own.as_deref() == Some(normalized_root.as_str())
                || workspace.contains(&normalized_root)
            {
                normalized_root
            } else if own.is_none() {
                self.retarget(
                    edge,
                    self.unmanifested_module_nodes(&origin, &modules, &root_name),
                );
                continue;
            } else if self
                .declared_external_modules(&self.source_path(&origin))
                .contains(&root_name)
            {
                // A leading segment declared beside this use is a local
                // module path.
                modules = segments.clone();
                local_root = true;
                own.clone().unwrap_or_default()
            } else {
                // An external crate path must not bind to a local module.
                continue;
            };
            let source = self.source_path(&origin);
            let (parent_file, base) = if root_name == "super" {
                let crate_lib = self.lib_file_for_crate(&target_crate, &origin);
                let Some(parent_file) = self.super_parent_file(&origin, crate_lib.as_deref())
                else {
                    continue;
                };
                let parent = source.parent().unwrap_or(Path::new(""));
                let base = if Self::name_of(&source) == "mod.rs" {
                    parent.parent().unwrap_or(Path::new("")).to_path_buf()
                } else {
                    parent.to_path_buf()
                };
                (parent_file, base)
            } else if root_name == "self" || local_root {
                let base = Self::submodule_base(&source, &["lib.rs", "main.rs", "mod.rs"]);
                (source.clone(), base)
            } else {
                let Some(lib_file) = self.lib_file_for_crate(&target_crate, &origin) else {
                    continue;
                };
                let base = lib_file.parent().unwrap_or(Path::new("")).to_path_buf();
                (lib_file, base)
            };
            let candidates = self.module_nodes_from(&base, &modules, Some(parent_file));
            self.retarget(edge, candidates);
        }
    }
    fn retarget(&self, edge: &mut Value, candidates: Vec<&Value>) {
        if let [only] = candidates.as_slice()
            && let Some(id) = only.get("id").filter(|id| id.is_string())
        {
            edge["target"] = id.clone();
        }
    }
}
/// The crate scope of the Rust stub rewire (Graphify 0.9.96, #4699).
struct RustScope {
    crates: RustCrates,
    workspace: BTreeSet<String>,
    reexports: BTreeMap<(String, String), BTreeSet<String>>,
}
impl RustScope {
    /// The candidates in a crate the stub's `use` names (`_rust_use_roots`,
    /// `crate` for its own file's crate). A stub or candidate with no
    /// `Cargo.toml` above it keeps the label-only binding. The named crate
    /// wins when it has the definition; a crate it re-exports from counts
    /// after it.
    fn in_stub_crate<'v>(&self, stub: &Value, candidates: Vec<&'v Value>) -> Vec<&'v Value> {
        let origin = s(stub, "origin_file");
        if !origin.ends_with(".rs") {
            return candidates;
        }
        let Some(own) = self.crates.of(origin) else {
            return candidates;
        };
        let mut roots = stub
            .get("_rust_use_roots")
            .and_then(Value::as_array)
            .map(|roots| roots.iter().map(string).collect::<Vec<_>>())
            .unwrap_or_default();
        if roots.is_empty() {
            roots.push("crate".into());
        }
        let label = string(stub.get("label").unwrap_or(&Value::Null));
        let named = roots
            .into_iter()
            .map(|root| if root == "crate" { own.clone() } else { root })
            .filter(|c| self.workspace.contains(c))
            .collect::<BTreeSet<_>>();
        let mut allowed = named.clone();
        for root in &named {
            if let Some(more) = self.reexports.get(&(root.clone(), label.clone())) {
                allowed.extend(more.iter().cloned());
            }
        }
        let keep = |scope: &BTreeSet<String>| {
            candidates
                .iter()
                .copied()
                .filter(|c| {
                    let sf = s(c, "source_file");
                    !sf.ends_with(".rs") || self.crates.of(sf).is_none_or(|k| scope.contains(&k))
                })
                .collect::<Vec<_>>()
        };
        let scoped = keep(&named);
        if scoped.len() == 1 {
            scoped
        } else {
            keep(&allowed)
        }
    }
}
fn rewire_unique_stub_edges_with(
    nodes: &[Value],
    lent: &[&Value],
    edges: &mut [Value],
    root: Option<&Path>,
    python: &PythonOrigins,
) -> FxHashMap<String, String> {
    let view = || nodes.iter().chain(lent.iter().copied());
    // Rust (Graphify 0.9.96, #4699): the crates the corpus contains; a `use`
    // naming any other is a dependency outside the scan.
    let crates = RustCrates {
        root: root.map(Path::to_path_buf),
        by_dir: Default::default(),
    };
    let workspace = view()
        .filter(|n| s(n, "source_file").ends_with(".rs"))
        .filter_map(|n| crates.of(s(n, "source_file")))
        .collect::<BTreeSet<_>>();
    {
        let all = view().collect::<Vec<_>>();
        RustModulePaths {
            nodes: &all,
            crates: &crates,
            root,
            declared: Default::default(),
        }
        .rewire(edges, &workspace);
    }
    // A crate can re-export another crate's item (`pub use core::Thing;`),
    // so an import naming the re-exporting crate reaches the defining one:
    // (re-exporting crate, label) -> the crates it re-exports from, with
    // `pub use` chains across crates followed.
    let mut reexports: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    for e in edges.iter() {
        let Some(info) = e.get("_rust_pub_use").filter(|v| v.is_object()) else {
            continue;
        };
        let Some(owner) = crates.of(s(e, "source_file")) else {
            continue;
        };
        let root = string(info.get("root").unwrap_or(&Value::Null));
        if root != "crate" {
            reexports
                .entry((owner, string(info.get("label").unwrap_or(&Value::Null))))
                .or_default()
                .insert(root);
        }
    }
    for _ in 0..workspace.len() {
        let mut changed = false;
        for key in reexports.keys().cloned().collect::<Vec<_>>() {
            let more = reexports[&key]
                .iter()
                .flat_map(|root| {
                    reexports
                        .get(&(root.clone(), key.1.clone()))
                        .into_iter()
                        .flatten()
                        .cloned()
                })
                .collect::<BTreeSet<_>>();
            let targets = reexports.get_mut(&key).unwrap();
            if !more.is_subset(targets) {
                targets.extend(more);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let scope = RustScope {
        crates,
        workspace,
        reexports,
    };
    // Every table here is only looked up, never iterated, so hash tables give
    // the same result as ordered maps without the string comparisons.
    let mut defs: FxHashMap<String, Vec<&Value>> = FxHashMap::default();
    let mut ci: FxHashMap<String, Vec<&Value>> = FxHashMap::default();
    let mut funcs: FxHashMap<String, Vec<&Value>> = FxHashMap::default();
    let mut stubs = vec![];
    for n in view() {
        let key = node_label_key(s(n, "label"), false);
        if key.is_empty() {
            continue;
        }
        if !s(n, "source_file").is_empty() {
            if is_type_like_definition(n) {
                defs.entry(key).or_default().push(n);
                if case_insensitive(s(n, "source_file")) {
                    ci.entry(node_label_key(s(n, "label"), true))
                        .or_default()
                        .push(n);
                }
            } else if top_function(n) {
                funcs.entry(key).or_default().push(n);
            }
        } else if !n.get("_cpp_std").is_some_and(crate::build::truthy) {
            // The standard library's own type: never a project symbol
            // (Graphify 0.9.112, #5219).
            stubs.push(n);
        }
    }
    // A stub whose id a definition already holds is that definition: an
    // incremental run sees both when the definition sits in an unchanged
    // file. Rewiring it by label would move the definition's own edges to
    // a same-named neighbour (Graphify 0.9.128, 5c5fbe0b).
    let defined_ids = view()
        .filter(|n| !s(n, "source_file").is_empty())
        .map(|n| s(n, "id"))
        .collect::<FxHashSet<_>>();
    stubs.retain(|n| !defined_ids.contains(s(n, "id")));
    drop(defined_ids);
    let stub_ids = stubs.iter().map(|n| s(n, "id")).collect::<FxHashSet<_>>();
    let mut fams: FxHashMap<String, BTreeSet<&str>> = FxHashMap::default();
    let mut supers = FxHashSet::default();
    for e in edges.iter() {
        for endpoint in ["source", "target"] {
            let id = s(e, endpoint);
            if stub_ids.contains(id) {
                if let Some(f) = family(s(e, "source_file")) {
                    fams.entry(id.into()).or_default().insert(f);
                }
                if endpoint == "target"
                    && ["inherits", "implements", "extends"].contains(&s(e, "relation"))
                {
                    supers.insert(id);
                }
            }
        }
    }
    let empty = vec![];
    let absolute = |source: &str| match root {
        Some(root) => resolved(&root.join(source)),
        None => resolved(Path::new(source)),
    };
    let same_source = |source: &str, file: &str| absolute(source).as_path() == Path::new(file);
    let mut map = FxHashMap::default();
    // Every crate's `use crate::x::X` names the same bare stub id, but each
    // stub resolves within its own file's crate: a Rust edge takes its own
    // file's answer, `None` when that file's stub found no unique match or
    // two of its stubs disagree (Graphify 0.9.112, #5240).
    let mut file_map: FxHashMap<(String, String), Option<String>> = FxHashMap::default();
    for n in stubs {
        let id = s(n, "id");
        if id.is_empty() {
            continue;
        }
        if let Some(module) = n["_python_annotation_module"]
            .as_str()
            .filter(|m| !m.is_empty())
        {
            // `models.Response` binds only to the definition of that name in
            // the one scanned file `models` answers to (Graphify 0.9.133,
            // #6176).
            if let Some(file) = python.file_of(module) {
                let held = defs
                    .get(&node_label_key(s(n, "label"), false))
                    .unwrap_or(&empty)
                    .iter()
                    .filter(|c| same_source(s(c, "source_file"), file))
                    .collect::<Vec<_>>();
                if let [only] = held.as_slice() {
                    map.insert(id.to_string(), s(only, "id").to_string());
                }
            }
            continue;
        }
        if let Some(qualifier) = n["_cpp_qualifier"].as_str().filter(|q| !q.is_empty()) {
            // `Clock::duration` binds only to a definition whose qualified
            // name ends with `Clock::duration`. A same-labelled node without
            // that qualifier (a field `duration` of an unrelated struct) is
            // not it, and no case-insensitive or function fallback applies
            // (Graphify 0.9.127, #5219).
            let label = string(n.get("label").unwrap_or(&Value::Null));
            let qualified = defs
                .get(&node_label_key(s(n, "label"), false))
                .unwrap_or(&empty)
                .iter()
                .filter(|c| {
                    c["_cpp_qualified"].as_str().is_some_and(|q| {
                        crate::extractors::engine_types::cpp_qualified_matches(q, qualifier, &label)
                    })
                })
                .collect::<Vec<_>>();
            if let [only] = qualified.as_slice() {
                let target = s(only, "id");
                if !target.is_empty() && target != id {
                    map.insert(id.to_string(), target.to_string());
                }
            }
            continue;
        }
        let mut candidates = scope.in_stub_crate(
            n,
            defs.get(&node_label_key(s(n, "label"), false))
                .unwrap_or(&empty)
                .clone(),
        );
        // A YAML mapping key (`command:` in a docker-compose file) is data,
        // not a definition code can name: a stub referenced from code never
        // binds to one (Graphify 0.9.127, 77fd04fa).
        if fams.get(id).is_some_and(|f| !f.is_empty()) {
            candidates.retain(|c| !is_yaml_source(s(c, "source_file")));
        }
        // #4283: a Rust type with `impl` blocks in other files has one node
        // per file, but only its declaration carries `_rust_declaration_count`.
        // Exactly one declaration in total is one type; anything else (or a
        // same-named candidate in another language) keeps the stub.
        if candidates.len() > 1
            && candidates
                .iter()
                .all(|c| family(s(c, "source_file")) == Some("rust"))
        {
            let declared = candidates
                .iter()
                .filter(|c| c.get("_rust_declaration_count").is_some_and(truthy))
                .copied()
                .collect::<Vec<_>>();
            if declared.len() == 1 && equals_one(&declared[0]["_rust_declaration_count"]) {
                candidates = declared;
            }
        }
        if candidates.len() != 1 {
            candidates = scope.in_stub_crate(
                n,
                ci.get(&node_label_key(s(n, "label"), true))
                    .unwrap_or(&empty)
                    .clone(),
            );
        }
        if candidates.len() != 1 {
            let f = &scope.in_stub_crate(
                n,
                funcs
                    .get(&node_label_key(s(n, "label"), false))
                    .unwrap_or(&empty)
                    .clone(),
            );
            if f.len() == 1 && !supers.contains(id) {
                let allowed = fams.get(id);
                if allowed.is_none_or(BTreeSet::is_empty)
                    || family(s(f[0], "source_file"))
                        .is_none_or(|f| allowed.is_some_and(|a| a.contains(f)))
                {
                    candidates = f.clone();
                }
            }
        }
        let mut resolved = None;
        if candidates.len() == 1 {
            let target = s(candidates[0], "id");
            if !target.is_empty() && target != id {
                resolved = Some(target.to_string());
            }
        }
        let origin = s(n, "origin_file");
        if origin.ends_with(".rs") {
            let key = (id.to_string(), origin.to_string());
            let kept = match file_map.get(&key) {
                Some(old) if *old != resolved => None,
                _ => resolved.clone(),
            };
            file_map.insert(key, kept);
        }
        if let Some(target) = resolved {
            map.insert(id.to_string(), target);
        }
    }
    // SQL (Graphify 0.9.94, #4653): a table no file defines is one table however
    // many files read it, so the per-file stubs of one name fold into a single
    // node, the smallest id (not the first seen, which would follow the file
    // order). A same-named definition in another language is not this table.
    let real_by_id = view()
        .filter(|n| !s(n, "source_file").is_empty())
        .map(|n| (s(n, "id"), n))
        .collect::<FxHashMap<_, _>>();
    let mut sql_stubs: FxHashMap<String, Vec<String>> = FxHashMap::default();
    for n in view() {
        let id = s(n, "id");
        if id.is_empty()
            || !s(n, "source_file").is_empty()
            || node_label_key(s(n, "label"), false).is_empty()
            || !s(n, "origin_file").to_lowercase().ends_with(".sql")
        {
            continue;
        }
        if map
            .get(id)
            .and_then(|target| real_by_id.get(target.as_str()))
            .and_then(|target| family(s(target, "source_file")))
            .is_some_and(|f| f != "sql")
        {
            map.remove(id);
        }
        if !map.contains_key(id) {
            let label = n
                .get("label")
                .map(crate::python_compat::string)
                .unwrap_or_default();
            sql_stubs
                .entry(crate::extractors::sql::norm_ident(&label))
                .or_default()
                .push(id.to_string());
        }
    }
    for ids in sql_stubs.values() {
        let survivor = ids.iter().min().cloned().unwrap_or_default();
        for id in ids {
            if *id != survivor {
                map.insert(id.clone(), survivor.clone());
            }
        }
    }
    let by_id = view().map(|n| (s(n, "id"), n)).collect::<FxHashMap<_, _>>();
    // A Rust stub bound by its label alone is a guess: no `use` naming this
    // crate or a scanned one vouches for it, so its rewired edges are
    // INFERRED (Graphify 0.9.96, #4699).
    let by_name_only = {
        let use_targets = edges
            .iter()
            .filter(|e| e.get("_rust_use_name").is_some_and(truthy))
            .map(|e| s(e, "target"))
            .collect::<FxHashSet<_>>();
        map.keys()
            .filter(|id| !use_targets.contains(id.as_str()))
            .filter(|id| {
                by_id.get(id.as_str()).is_some_and(|n| {
                    s(n, "origin_file").ends_with(".rs")
                        && !n
                            .get("_rust_use_roots")
                            .and_then(Value::as_array)
                            .is_some_and(|roots| {
                                roots.iter().any(|r| {
                                    r == "crate"
                                        || r.as_str().is_some_and(|r| scope.workspace.contains(r))
                                })
                            })
                })
            })
            .cloned()
            .collect::<FxHashSet<String>>()
    };
    for e in edges.iter_mut() {
        let sf = s(e, "source_file").to_string();
        let scoped = is_dotnet_source_file(&e["source_file"])
            && ["inherits", "implements", "references", "imports"].contains(&s(e, "relation"));
        for endpoint in ["source", "target"] {
            let old = s(e, endpoint);
            let own = if endpoint == "target" && !file_map.is_empty() {
                file_map.get(&(old.to_string(), sf.clone()))
            } else {
                None
            };
            let Some(new) = (match own {
                Some(answer) => answer.as_ref(),
                None => map.get(old),
            }) else {
                continue;
            };
            let target = by_id.get(new.as_str());
            // An annotation naming a type its file imports from a module the
            // importer cannot see binds only to that module's own file, in
            // another source root (Graphify 0.9.133, #6176).
            if endpoint == "target"
                && !python.unresolved.is_empty()
                && s(e, "relation") == "references"
                && matches!(
                    s(e, "context"),
                    "parameter_type" | "return_type" | "generic_arg"
                )
                && !sf.is_empty()
                && let Some(names) = python.unresolved.get(&absolute(&sf))
                && let Some(module) = names.get(by_id.get(old).map_or("", |n| s(n, "label")))
                && python.file_of(module).is_none_or(|file| {
                    target.is_none_or(|n| {
                        s(n, "source_file").is_empty() || !same_source(s(n, "source_file"), file)
                    })
                })
            {
                continue;
            }
            if scoped && target.is_some_and(|n| is_cs_file(&n["source_file"])) {
                continue;
            }
            if endpoint == "target"
                && ["inherits", "implements", "extends"].contains(&s(e, "relation"))
                && let Some(f) = family(&sf)
            {
                let label = by_id.get(old).map(|n| s(n, "label").trim()).unwrap_or("");
                let builtin = CONSTANTS["_LANGUAGE_BUILTIN_BASE_CLASSES"][f]
                    .as_array()
                    .is_some_and(|a| {
                        a.iter().any(|v| {
                            if case_insensitive(&sf) {
                                v.as_str().unwrap_or("").eq_ignore_ascii_case(label)
                            } else {
                                v == label
                            }
                        })
                    });
                if builtin
                    && target
                        .and_then(|n| family(s(n, "source_file")))
                        .is_some_and(|g| g != f)
                {
                    continue;
                }
            }
            // Graphify 0.9.76 (#2207): per edge, a unique candidate in another
            // language family is refused, so a missing base stays on its stub;
            // a same-family referrer of the same stub still rewires.
            if let (Some(edge_family), Some(candidate_family)) = (
                family(&sf),
                target.and_then(|n| family(s(n, "source_file"))),
            ) && edge_family != candidate_family
            {
                continue;
            }
            let guessed = endpoint == "target" && by_name_only.contains(old);
            e[endpoint] = json!(new);
            if guessed {
                e["confidence"] = json!("INFERRED");
            }
        }
    }
    map
}
pub fn merge_swift_extensions<P: PerFile>(
    per: &[P],
    nodes: &mut Vec<Value>,
    edges: &mut Vec<Value>,
) {
    let mut ext = BTreeMap::new();
    for r in per {
        for e in r.at("swift_extensions").as_array().into_iter().flatten() {
            ext.insert(s(e, "nid").to_string(), s(e, "label").to_string());
        }
    }
    if ext.is_empty() {
        return;
    }
    let contained = edges
        .iter()
        .filter(|e| s(e, "relation") == "contains")
        .map(|e| s(e, "target"))
        .collect::<BTreeSet<_>>();
    let mut defs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for n in nodes.iter() {
        let id = s(n, "id");
        let l = s(n, "label");
        if !ext.contains_key(id)
            && !l.is_empty()
            && family(s(n, "source_file")) == Some("native")
            && !is_language_builtin(l)
            && !s(n, "source_file").is_empty()
            && contained.contains(id)
            && is_type_like_definition(n)
        {
            defs.entry(l.into()).or_default().push(id.into());
        }
    }
    let mut map = BTreeMap::new();
    for (id, label) in ext {
        if let Some(c) = defs.get(&label).filter(|c| c.len() == 1)
            && c[0] != id
        {
            map.insert(id, c[0].clone());
        }
    }
    if map.is_empty() {
        return;
    }
    nodes.retain(|n| !map.contains_key(s(n, "id")));
    let mut seen = BTreeSet::new();
    edges.retain_mut(|e| {
        let src = map.get(s(e, "source")).cloned();
        let tgt = map.get(s(e, "target")).cloned();
        let changed = src.is_some() || tgt.is_some();
        if let Some(s) = src {
            e["source"] = json!(s);
        }
        if let Some(t) = tgt {
            e["target"] = json!(t);
        }
        if changed && e["source"] == e["target"] {
            return false;
        }
        let key = [
            "source",
            "target",
            "relation",
            "source_file",
            "source_location",
        ]
        .map(|k| e.get(k).cloned().unwrap_or(Value::Null).to_string());
        let unique = seen.insert(key);
        !changed || unique
    });
}
/// `_merge_csharp_partial_class_nodes` (#2332, #2411): one node per C#
/// partial type. Runs after `disambiguate_colliding_node_ids`, so a half
/// whose id collides with another file's node is already salted apart
/// (0.9.91, #4411), and before the stub rewire and the resolvers.
pub fn merge_csharp_partials(
    per: &mut [Value],
    nodes: &mut Vec<Value>,
    edges: &mut Vec<Value>,
    paths: &[PathBuf],
    root: &Path,
) {
    merge_csharp_partials_of(per, nodes, edges, paths, root);
}
/// [`merge_csharp_partials`] over per-file results in either form.
pub(crate) fn merge_csharp_partials_of<P: PerFile>(
    per: &mut [P],
    nodes: &mut Vec<Value>,
    edges: &mut Vec<Value>,
    paths: &[PathBuf],
    root: &Path,
) {
    let mut id_path = BTreeMap::new();
    for (r, p) in per.iter().zip(paths) {
        for n in r.nodes().into_iter().flatten() {
            id_path.entry(rs(n, "id").to_string()).or_insert(p);
        }
    }
    let stop = resolved(root);
    let projects = paths
        .iter()
        .filter(|p| {
            [".csproj", ".fsproj", ".vbproj"]
                .contains(&crate::extract_languages::suffix(p).as_str())
        })
        .map(|p| resolved(p).parent().unwrap_or(Path::new(".")).to_path_buf())
        .collect::<BTreeSet<_>>();
    let assembly = |id: &str| {
        if let Some(p) = id_path.get(id) {
            for d in resolved(p).parent().into_iter().flat_map(Path::ancestors) {
                if projects.contains(d) || {
                    crate::inputs::listing(d);
                    std::fs::read_dir(d).is_ok_and(|items| {
                        items.flatten().any(|e| {
                            [".csproj", ".fsproj", ".vbproj"]
                                .contains(&crate::extract_languages::suffix(&e.path()).as_str())
                        })
                    })
                } {
                    return d.to_string_lossy().into_owned();
                }
                if d == stop {
                    break;
                }
            }
        }
        String::new()
    };
    // Grouped by (namespace, type path, assembly). `type_path` names the type
    // with its enclosing types and arities (`Outer`1.Inner`), so nested halves
    // only meet under the same outer and `Foo` / `Foo<T>` stay apart (#4249,
    // #4363); a nested type without one stays unmerged.
    let mut groups: BTreeMap<(String, String, String), Vec<&Value>> = BTreeMap::new();
    for n in nodes.iter() {
        let md = &n["metadata"];
        if !is_cs_file(&n["source_file"])
            || s(n, "file_type") != "code"
            || !md.get("is_partial").is_some_and(truthy)
        {
            continue;
        }
        let type_path = match md.get("type_path").filter(|v| truthy(v)) {
            Some(path) => string(path),
            None if md.get("is_nested_type").is_some_and(truthy) => continue,
            None if truthy(&n["label"]) => string(&n["label"]),
            None => continue,
        };
        groups
            .entry((
                s(md, "namespace").to_string(),
                type_path,
                assembly(s(n, "id")),
            ))
            .or_default()
            .push(n);
    }
    let mut map = BTreeMap::new();
    for g in groups.values_mut().filter(|g| g.len() > 1) {
        g.sort_by_key(|n| (s(n, "source_file"), s(n, "source_location"), s(n, "id")));
        for n in &g[1..] {
            if n["id"] != g[0]["id"] {
                map.insert(s(n, "id").to_string(), s(g[0], "id").to_string());
            }
        }
    }
    if map.is_empty() {
        return;
    }
    nodes.retain(|n| !map.contains_key(s(n, "id")));
    // Only self-loops the merge itself creates are dropped, and only edges the
    // merge rewrote are deduped (Graphify 117e6b4): an untouched recursive call
    // anywhere in the corpus survives a partial class elsewhere.
    let key_of = |e: &Value| {
        [
            "source",
            "target",
            "relation",
            "source_file",
            "source_location",
        ]
        .map(|k| e.get(k).cloned().unwrap_or(Value::Null).to_string())
    };
    let mut seen = BTreeSet::new();
    let mut kept = Vec::with_capacity(edges.len());
    for mut e in std::mem::take(edges) {
        let src0 = s(&e, "source").to_string();
        let tgt0 = s(&e, "target").to_string();
        let src = map.get(&src0).cloned();
        let tgt = map.get(&tgt0).cloned();
        if src.is_none() && tgt.is_none() {
            seen.insert(key_of(&e));
            kept.push(e);
            continue;
        }
        let new_src = src.clone().unwrap_or_else(|| src0.clone());
        let new_tgt = tgt.clone().unwrap_or_else(|| tgt0.clone());
        if new_src == new_tgt && e.get("source") != e.get("target") {
            continue;
        }
        if let Some(id) = src {
            e["source"] = json!(id);
        }
        if let Some(id) = tgt {
            e["target"] = json!(id);
        }
        if seen.insert(key_of(&e)) {
            kept.push(e);
        }
    }
    *edges = kept;
    for r in per {
        if let Some(raw) = r.raw_calls_mut() {
            for call in raw {
                if let Some(id) = map.get(rs(call, "caller_nid")) {
                    call.rec_set_str("caller_nid", id);
                }
                // A Markdown file citation's section owner follows its node
                // the same way (Graphify 0.9.105, #4804).
                if let Some(id) = map.get(rs(call, "evidence_owner")) {
                    call.rec_set_str("evidence_owner", id);
                }
            }
        }
    }
}
/// `_drop_shadowed_csharp_partial_bases`: a merged partial type whose halves
/// resolved the same base differently (one half could not see it) keeps the
/// real base and drops the bare-name placeholder beside it. A placeholder
/// written qualified or through a `using` alias may be a different type that
/// only shares the simple name, so it stays (#4363). When several halves
/// resolve the same real base, their edges collapse into one (#5249).
pub fn drop_shadowed_csharp_partial_bases(nodes: &[Value], edges: &mut Vec<Value>) {
    // `str(item.get(key, ""))`.
    let text = |item: &Value, key: &str| {
        item.get(key)
            .map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| string(v)))
            .unwrap_or_default()
    };
    let by_id = nodes
        .iter()
        .map(|n| (text(n, "id"), n))
        .collect::<FxHashMap<_, _>>();
    let node = |id: &str| by_id.get(id).copied().unwrap_or(&Value::Null);
    // `using X = ...;` aliases per file, from the C# import edges.
    let mut aliases: FxHashMap<String, FxHashSet<String>> = FxHashMap::default();
    for e in edges.iter() {
        let md = &e["metadata"];
        if !md.is_object() || md["using_kind"] != "alias" {
            continue;
        }
        if let Some(alias) = md["alias"].as_str().filter(|a| !a.is_empty()) {
            aliases
                .entry(text(node(&text(e, "source")), "source_file"))
                .or_default()
                .insert(alias.to_string());
        }
    }
    let partial_cs = |id: &str| {
        let n = node(id);
        text(n, "source_file").ends_with(".cs")
            && n["metadata"].get("is_partial").is_some_and(truthy)
    };
    let mut real: FxHashMap<String, FxHashSet<String>> = FxHashMap::default();
    for e in edges.iter() {
        if !matches!(s(e, "relation"), "inherits" | "implements") {
            continue;
        }
        let source = text(e, "source");
        if !partial_cs(&source) {
            continue;
        }
        let target = node(&text(e, "target"));
        if target.get("source_file").is_some_and(truthy) {
            real.entry(source)
                .or_default()
                .insert(text(target, "label"));
        }
    }
    if real.is_empty() {
        return;
    }
    let shadowed = |e: &Value| {
        if !matches!(s(e, "relation"), "inherits" | "implements") {
            return false;
        }
        let Some(names) = real.get(&text(e, "source")).filter(|n| !n.is_empty()) else {
            return false;
        };
        let target = node(&text(e, "target"));
        let label = text(target, "label");
        if target.get("source_file").is_some_and(truthy) || !names.contains(&label) {
            return false;
        }
        if e["metadata"].is_object() && e["metadata"].get("qualified").is_some_and(truthy) {
            return false;
        }
        !aliases
            .get(&text(e, "source_file"))
            .is_some_and(|a| a.contains(&label))
    };
    // Halves that both resolve the base leave one edge each to the same real
    // type; after the merge that is one base, so keep one edge (Graphify
    // 0.9.126, #5249).
    let mut seen: FxHashSet<(String, String, String)> = FxHashSet::default();
    edges.retain(|e| {
        if shadowed(e) {
            return false;
        }
        if !matches!(s(e, "relation"), "inherits" | "implements") {
            return true;
        }
        let source = text(e, "source");
        if !real.contains_key(&source) {
            return true;
        }
        seen.insert((text(e, "relation"), source, text(e, "target")))
    });
}
/// `_C_FAMILY_HEADER_EXTS`.
const C_FAMILY_HEADER_EXTS: &[&str] = &[".h", ".hpp", ".hh", ".hxx", ".cuh", ".inl"];
/// `_resolve_c_include_edges` (#4354): a quoted `#include`/`#import` the
/// including file's directory could not satisfy (its edge carries
/// `metadata.raw_include` and `include_kind: "quoted"`) binds to the header
/// file node whose path ends with the written path: exact case first, then
/// case-insensitively, and among several the one sharing the longest
/// directory prefix with the includer (a tie binds nothing). `./`, `../` and
/// absolute spellings are never guessed. A bound edge drops `target_file`.
pub fn resolve_c_include_edges(edges: &mut [Value], nodes: &[&Value], root: Option<&Path>) {
    if edges.is_empty() || nodes.is_empty() {
        return;
    }
    let key_of = |source: &str| match root {
        Some(root) => crate::extractors::resolution::source_key(source, root),
        None => source.to_string(),
    };
    let mut exact: FxHashMap<String, Vec<(&Value, String)>> = FxHashMap::default();
    let mut folded: FxHashMap<String, Vec<(&Value, String)>> = FxHashMap::default();
    for n in nodes.iter().copied() {
        if s(n, "type") == "namespace" || s(n, "file_type") == "rationale" {
            continue;
        }
        let Some(sf) = n.get("source_file").filter(|v| truthy(v)).map(string) else {
            continue;
        };
        let name = Path::new(&sf)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !C_FAMILY_HEADER_EXTS
            .contains(&crate::path_syntax::suffix(&name).to_lowercase().as_str())
            || n.get("label").and_then(Value::as_str) != Some(name.as_str())
            || !n.get("id").is_some_and(truthy)
        {
            continue;
        }
        let candidate = key_of(&sf).replace('\\', "/");
        let candidate = candidate.trim_end_matches('/').to_string();
        let basename = candidate.rsplit('/').next().unwrap_or("").to_string();
        exact
            .entry(basename.clone())
            .or_default()
            .push((n, candidate.clone()));
        folded
            .entry(basename.to_lowercase())
            .or_default()
            .push((n, candidate));
    }
    if exact.is_empty() {
        return;
    }
    for e in edges.iter_mut() {
        if s(e, "relation") != "imports" {
            continue;
        }
        let md = &e["metadata"];
        let angle = md["include_kind"] == "angle";
        if !md.is_object() || (md["include_kind"] != "quoted" && !angle) {
            continue;
        }
        let Some(raw) = md["raw_include"].as_str().filter(|r| !r.is_empty()) else {
            continue;
        };
        let wanted = raw.replace('\\', "/");
        let wanted = wanted.trim_matches(crate::dedup_strings::whitespace);
        // An angle include without a directory (`<functional>`,
        // `<config.h>`) names no path to match (Graphify 0.9.112, #5218).
        if angle && !wanted.contains('/') {
            continue;
        }
        if wanted.is_empty()
            || wanted.starts_with("./")
            || wanted.starts_with("../")
            || wanted.starts_with('/')
            || Path::new(raw).is_absolute()
        {
            continue;
        }
        let base = wanted.rsplit('/').next().unwrap_or("");
        if base.is_empty() {
            continue;
        }
        let suffix = format!("/{wanted}");
        let mut matches = exact
            .get(base)
            .into_iter()
            .flatten()
            .filter(|(_, c)| c == wanted || c.ends_with(&suffix))
            .collect::<Vec<_>>();
        if matches.is_empty() {
            let (lower, lower_suffix) = (wanted.to_lowercase(), suffix.to_lowercase());
            matches = folded
                .get(&base.to_lowercase())
                .into_iter()
                .flatten()
                .filter(|(_, c)| {
                    let c = c.to_lowercase();
                    c == lower || c.ends_with(&lower_suffix)
                })
                .collect();
        }
        let winner = match matches.as_slice() {
            [] => continue,
            [(node, _)] => Some(*node),
            _ => {
                let includer = key_of(s(e, "source_file")).replace('\\', "/");
                let includer = includer.trim_end_matches('/');
                let dirs = |p: &str| {
                    let mut parts = p.split('/').map(str::to_string).collect::<Vec<_>>();
                    parts.pop();
                    parts
                };
                let mine = dirs(includer);
                let scored = matches
                    .iter()
                    .map(|(node, c)| {
                        let shared = mine
                            .iter()
                            .zip(dirs(c).iter())
                            .take_while(|(a, b)| a == b)
                            .count();
                        (shared, *node)
                    })
                    .collect::<Vec<_>>();
                let best = scored.iter().map(|(score, _)| *score).max().unwrap_or(0);
                let top = scored
                    .iter()
                    .filter(|(score, _)| *score == best)
                    .collect::<Vec<_>>();
                (top.len() == 1).then(|| top[0].1)
            }
        };
        if let Some(winner) = winner {
            e["target"] = winner["id"].clone();
            if let Some(m) = e.as_object_mut() {
                m.shift_remove("target_file");
            }
        }
    }
}
/// `_repoint_python_sys_path_imports` (Graphify 0.9.114, #5253): a plain
/// import in a file that adds a directory to `sys.path` (`sys.path.insert(0,
/// '../../bin')`) reaches the module file in that directory, so a member
/// call through it (`b.f()`) binds to the function, not to the file node.
/// Each entry is tried from the file's directory up to the root, then from
/// the root; only a unique hit repoints.
pub fn repoint_python_sys_path_imports<P: crate::extract::per_file::PerFile>(
    per: &[P],
    nodes: &[Value],
    edges: &mut [Value],
    root: &Path,
) {
    if !per
        .iter()
        .any(|r| crate::build::truthy(r.at("_python_sys_path_entries")))
    {
        return;
    }
    let ids = nodes.iter().map(|n| s(n, "id")).collect::<FxHashSet<_>>();
    let root_path = resolved(root);
    let absolute = |sf: &str| {
        let p = Path::new(sf);
        resolved(&if p.is_absolute() {
            p.to_path_buf()
        } else {
            root_path.join(p)
        })
    };
    let mut file_nodes: FxHashMap<PathBuf, &str> = FxHashMap::default();
    for n in nodes {
        let sf = s(n, "source_file");
        if sf.is_empty()
            || ![".py", ".pyi"].contains(&effective_suffix(Path::new(sf)).to_lowercase().as_str())
            || Path::new(sf)
                .file_name()
                .is_none_or(|f| s(n, "label") != f.to_string_lossy())
        {
            continue;
        }
        file_nodes.insert(absolute(sf), s(n, "id"));
    }
    for r in per {
        let Some(entries) = r.at("_python_sys_path_entries").as_array() else {
            continue;
        };
        let Some(sf) = r
            .nodes()
            .into_iter()
            .flatten()
            .map(|n| crate::resolver_registry::rs(n, "source_file"))
            .find(|f| !f.is_empty())
            .map(str::to_string)
        else {
            continue;
        };
        let file_dir = absolute(&sf)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let mut dirs: Vec<PathBuf> = vec![];
        for entry in entries.iter().filter_map(Value::as_str) {
            let mut current = file_dir.clone();
            loop {
                let candidate = resolved(&current.join(entry));
                if crate::inputs::is_dir(&candidate) && !dirs.contains(&candidate) {
                    dirs.push(candidate);
                }
                if current == root_path {
                    break;
                }
                match current.parent() {
                    Some(parent) if parent != current => current = parent.to_path_buf(),
                    _ => break,
                }
            }
            let candidate = resolved(&root_path.join(entry));
            if crate::inputs::is_dir(&candidate) && !dirs.contains(&candidate) {
                dirs.push(candidate);
            }
        }
        if dirs.is_empty() {
            continue;
        }
        for e in edges.iter_mut() {
            if !matches!(s(e, "relation"), "imports" | "imports_from") || s(e, "source_file") != sf
            {
                continue;
            }
            let target = s(e, "target");
            if ids.contains(target) || is_python_stdlib_module(target) {
                continue;
            }
            let mut hits = BTreeSet::new();
            for dir in &dirs {
                let hit = [
                    dir.join(format!("{target}.py")),
                    dir.join(format!("{target}.pyi")),
                    dir.join(target).join("__init__.py"),
                ]
                .iter()
                .find_map(|c| file_nodes.get(c).copied());
                if let Some(hit) = hit.filter(|h| *h != s(e, "source")) {
                    hits.insert(hit.to_string());
                }
            }
            if hits.len() == 1 {
                e["target"] = json!(hits.into_iter().next().unwrap());
            }
        }
    }
}
pub fn repoint_python_imports(
    paths: &[PathBuf],
    nodes: &[Value],
    edges: &mut [Value],
    root: &Path,
) {
    let root = resolved(root);
    let ids = nodes.iter().map(|n| s(n, "id")).collect::<BTreeSet<_>>();
    let mut aliases: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut sibling: BTreeMap<PathBuf, BTreeMap<String, BTreeSet<String>>> = BTreeMap::new();
    // `_repoint_python_package_imports` and `_repoint_python_sibling_imports`
    // in one pass: Python by effective suffix, packages by any initializer the
    // project declares Python (#2961), and a loose module or package named
    // like a stdlib module never captures a bare import of it (#4261).
    let python = |p: &Path| [".py", ".pyi"].contains(&effective_suffix(p).to_lowercase().as_str());
    let init = |p: &Path| {
        p.file_stem().is_some_and(|s| s == "__init__")
            && [".py", ".pyi"].contains(&effective_suffix(p).as_str())
    };
    for p in paths {
        if !python(p) {
            continue;
        }
        let full = resolved(p);
        let Ok(rel) = full.strip_prefix(&root) else {
            continue;
        };
        let parts = rel.components().collect::<Vec<_>>();
        let mut dir = full.parent().unwrap_or(Path::new(".")).to_path_buf();
        let mut levels = 0;
        while levels < parts.len().saturating_sub(1) && is_python_package_dir(&dir, &[".py"]) {
            levels += 1;
            dir = dir.parent().unwrap_or(&dir).to_path_buf();
        }
        let file = file_node_id(rel);
        // No initializer above the file: a PEP 420 namespace package under a
        // `src/` root imports from that root (Graphify 0.9.101).
        let module_parts = if levels > 0 {
            Some(&parts[parts.len() - levels - 1..])
        } else {
            namespace_src_module_parts(&parts)
        };
        if let Some(module_parts) = module_parts.filter(|m| m.len() < parts.len()) {
            let module = module_parts.iter().collect::<PathBuf>();
            aliases
                .entry(file_node_id(&module))
                .or_default()
                .insert(file.clone());
            if init(p) {
                aliases
                    .entry(make_id([module
                        .parent()
                        .unwrap_or(Path::new("."))
                        .to_string_lossy()
                        .as_ref()]))
                    .or_default()
                    .insert(file.clone());
            }
        }
        if !ids.contains(file.as_str()) {
            continue;
        }
        let is_pkg = init(&full);
        let parent = full.parent().unwrap_or(Path::new("."));
        let d = if is_pkg {
            parent.parent().unwrap_or(parent)
        } else {
            parent
        };
        let module = if is_pkg {
            parent.file_name()
        } else {
            full.file_stem()
        }
        .unwrap_or_default()
        .to_string_lossy();
        if !is_python_stdlib_module(&module) && !is_python_package_dir(d, &[".py", ".pyi"]) {
            sibling
                .entry(d.to_path_buf())
                .or_default()
                .entry(make_id([module.as_ref()]))
                .or_default()
                .insert(file);
        }
    }
    for e in edges {
        if !["imports", "imports_from"].contains(&s(e, "relation"))
            || !python(Path::new(s(e, "source_file")))
        {
            continue;
        }
        let target = s(e, "target");
        if !ids.contains(target)
            && let Some(targets) = aliases.get(target).filter(|t| t.len() == 1)
        {
            e["target"] = json!(targets.iter().next().unwrap());
        }
        let sf = s(e, "source_file");
        if sf.is_empty() {
            continue;
        }
        let full = resolved(&if Path::new(sf).is_absolute() {
            PathBuf::from(sf)
        } else {
            root.join(sf)
        });
        if let Some(t) = full
            .parent()
            .and_then(|p| sibling.get(p))
            .and_then(|a| a.get(s(e, "target")))
            .filter(|t| t.len() == 1)
        {
            let target = t.iter().next().unwrap();
            if target != s(e, "source") {
                e["target"] = json!(target);
            }
        }
    }
}
