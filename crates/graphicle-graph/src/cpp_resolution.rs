// Adapted from Graphify 0.9.103 (16218bfc), Apache-2.0; see NOTICE.md.
// Upstream: graphify/cpp_resolution.py
//! Conservative C++ type lookup for declared member-call receivers (Graphify
//! 0.9.106: 988389ce, f724030c, 6edd017f, 8bc5d1a7, bacb40c1, 0bea08b2,
//! a0e5ad6f).
//!
//! This is lexical name lookup over the facts extraction persisted, not a
//! C++ compiler: dependent types, alias templates, transitive using
//! directives and arbitrary template specializations stay unresolved, and an
//! unresolved name binds nothing.
use regex::Regex;
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::LazyLock;

const IDENTIFIER: &str = r"(?:::)?[A-Za-z_]\w*(?:::[A-Za-z_]\w*)*";

static QUALIFIERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(const|volatile)\b").unwrap());
static TRAILING_REFERENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*&&?\s*$").unwrap());
static SMART: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:::)?std::(?:unique_ptr|shared_ptr)\s*<\s*(.+)\s*>$").unwrap()
});
static SHAPED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"^({IDENTIFIER})\s*((?:\*\s*)*)$")).unwrap());
static SPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

/// One persisted lexical declaration (`_cpp_type_bindings` entry).
#[derive(Clone, Debug, Default)]
pub struct Binding {
    pub name: String,
    pub scope: String,
    pub target: String,
    pub alias: bool,
    pub complete: bool,
    pub directive: bool,
    pub namespace: bool,
    pub start: usize,
    pub end: usize,
    pub local: bool,
    pub block: usize,
    pub implicit_anonymous: bool,
}

impl Binding {
    fn from_value(v: &Value) -> Self {
        let text = |k: &str| v[k].as_str().unwrap_or("").to_string();
        let flag = |k: &str| crate::build::truthy(&v[k]);
        let number = |k: &str| v[k].as_u64().unwrap_or(0) as usize;
        Self {
            name: text("name"),
            scope: text("scope"),
            target: text("target"),
            alias: flag("alias"),
            complete: flag("complete"),
            directive: flag("directive"),
            namespace: flag("namespace"),
            start: number("start"),
            end: number("end"),
            local: flag("local"),
            block: number("block"),
            implicit_anonymous: flag("implicit_anonymous"),
        }
    }
    /// Visible from `source` at `position`: a file-scope declaration of an
    /// included file, or a declaration of this file whose extent holds it.
    fn visible_at(&self, file: &str, source: &str, position: usize) -> bool {
        if file != source {
            !self.local
        } else {
            self.start <= position && position < self.end
        }
    }
}

/// `"::".join(filter(None, (a, b)))`.
fn join(a: &str, b: &str) -> String {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.to_string(),
        (_, true) => a.to_string(),
        _ => format!("{a}::{b}"),
    }
}

/// The enclosing scope: `a::b` for `a::b::c`, `""` for `a`.
fn parent_scope(scope: &str) -> &str {
    scope.rsplit_once("::").map_or("", |(head, _)| head)
}

/// `posixpath.join(posixpath.dirname(path), name)`.
fn join_beside(path: &str, name: &str) -> String {
    if name.starts_with('/') {
        return name.to_string();
    }
    let dir = path.rsplit_once('/').map_or("", |(head, _)| head);
    let dir = if dir.is_empty() && path.starts_with('/') {
        "/"
    } else {
        dir
    };
    if dir.is_empty() {
        name.to_string()
    } else if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

type Visible = Rc<FxHashSet<String>>;

/// Where a name was found: a type definition, or an alias still to expand.
enum Found {
    Type(String),
    Alias(String, Binding),
}

/// A member's owner along a class and its bases.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Owner {
    /// The class that declares it.
    Found(String),
    /// No class on the path declares it.
    Absent,
    /// The lookup cannot be decided (an unknown base, an ambiguity).
    Unknown,
}

/// `CppTypeLookup`: the persisted AST facts of every C++ file, read once.
pub struct CppTypeLookup {
    nodes: FxHashMap<String, Value>,
    bindings: FxHashMap<String, Vec<(String, Binding)>>,
    types: FxHashMap<String, BTreeSet<String>>,
    class_scopes: FxHashSet<String>,
    imports: FxHashMap<String, Vec<(String, usize)>>,
    include_positions: FxHashMap<String, Vec<usize>>,
    namespaces: FxHashSet<String>,
    directives: FxHashMap<String, Vec<(String, Binding)>>,
    reachable_cache: RefCell<FxHashMap<(String, usize), Visible>>,
    member_cache: RefCell<FxHashMap<(String, String, String, usize), Owner>>,
}

impl CppTypeLookup {
    pub fn new<'a, E: crate::resolver_registry::Rec + 'a>(
        nodes: impl IntoIterator<Item = &'a Value>,
        edges: impl IntoIterator<Item = &'a E>,
    ) -> Self {
        let text = |n: &Value, k: &str| n[k].as_str().unwrap_or("").to_string();
        // `{n["id"]: n for n in nodes}`: the last node of an id, at the
        // position of its first.
        let mut order: Vec<String> = vec![];
        let mut by_id: FxHashMap<String, Value> = FxHashMap::default();
        for n in nodes {
            let id = text(n, "id");
            if by_id.insert(id.clone(), n.clone()).is_none() {
                order.push(id);
            }
        }
        let files = order
            .iter()
            .filter(|id| by_id[*id].get("_cpp_type_bindings").is_some())
            .cloned()
            .collect::<Vec<_>>();
        let mut lookup = Self {
            nodes: FxHashMap::default(),
            bindings: FxHashMap::default(),
            types: FxHashMap::default(),
            class_scopes: FxHashSet::default(),
            imports: FxHashMap::default(),
            include_positions: FxHashMap::default(),
            namespaces: FxHashSet::default(),
            directives: FxHashMap::default(),
            reachable_cache: RefCell::default(),
            member_cache: RefCell::default(),
        };
        for id in &files {
            let node = &by_id[id];
            let source = text(node, "source_file");
            for binding in node["_cpp_type_bindings"].as_array().into_iter().flatten() {
                let b = Binding::from_value(binding);
                let identity = join(&b.scope, &b.name);
                if b.complete {
                    lookup.class_scopes.insert(identity.clone());
                }
                if b.namespace {
                    lookup.namespaces.insert(identity.clone());
                }
                if b.directive {
                    lookup
                        .directives
                        .entry(b.scope.clone())
                        .or_default()
                        .push((source.clone(), b));
                    continue;
                }
                lookup
                    .bindings
                    .entry(identity)
                    .or_default()
                    .push((source.clone(), b));
            }
        }
        for id in &order {
            let n = &by_id[id];
            if n.get("_cpp_fields").is_some()
                && let Some(q) = n["_cpp_qualified"].as_str().filter(|q| !q.is_empty())
            {
                lookup
                    .types
                    .entry(q.to_string())
                    .or_default()
                    .insert(id.clone());
            }
        }
        let file_set = files.iter().cloned().collect::<FxHashSet<_>>();
        let mut files_by_source: FxHashMap<String, String> = FxHashMap::default();
        for id in &files {
            files_by_source.insert(text(&by_id[id], "source_file"), id.clone());
        }
        let files_by_path = files_by_source
            .iter()
            .map(|(path, id)| {
                (
                    crate::paths::posix_normpath(&path.replace('\\', "/")),
                    id.clone(),
                )
            })
            .collect::<FxHashMap<_, _>>();
        for edge in edges {
            let field = |k: &str| crate::resolver_registry::rs(edge, k).to_string();
            if field("relation") != "imports" {
                continue;
            }
            let Some(source_id) = Some(field("source")).filter(|s| file_set.contains(s)) else {
                continue;
            };
            let target_id = field("target");
            let mut target = if file_set.contains(&target_id) {
                Some(target_id.clone())
            } else {
                by_id
                    .get(&target_id)
                    .and_then(|n| files_by_source.get(n["source_file"].as_str().unwrap_or("")))
                    .cloned()
            };
            let source = &by_id[&source_id];
            let location = match edge.rec_get("source_location") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => "None".to_string(),
                Some(other) => other.to_string(),
            };
            let line = location.strip_prefix('L').unwrap_or(&location);
            let position = source["_cpp_include_positions"][line].as_u64();
            if let Some(path) = source["_cpp_include_paths"][line].as_str() {
                let literal = crate::paths::posix_normpath(&path.replace('\\', "/"));
                let beside = crate::paths::posix_normpath(&join_beside(
                    &text(source, "source_file").replace('\\', "/"),
                    &literal,
                ));
                target = files_by_path
                    .get(&beside)
                    .or_else(|| files_by_path.get(&literal))
                    .cloned()
                    .or(target);
            }
            if let (Some(position), Some(target)) = (position, target) {
                lookup
                    .imports
                    .entry(text(source, "source_file"))
                    .or_default()
                    .push((text(&by_id[&target], "source_file"), position as usize));
            }
        }
        for imports in lookup.imports.values_mut() {
            imports.sort_by_key(|item| item.1);
        }
        lookup.include_positions = lookup
            .imports
            .iter()
            .map(|(source, imports)| (source.clone(), imports.iter().map(|i| i.1).collect()))
            .collect();
        lookup.nodes = by_id;
        lookup
    }

    /// The files visible from `source` at `position`: itself, and what its
    /// includes before that point reach, transitively.
    pub fn reachable(&self, source: &str, position: usize) -> Visible {
        let at = self
            .include_positions
            .get(source)
            .map_or(0, |p| p.partition_point(|x| *x < position));
        let key = (source.to_string(), at);
        if let Some(hit) = self.reachable_cache.borrow().get(&key) {
            return hit.clone();
        }
        let mut visible = FxHashSet::default();
        visible.insert(source.to_string());
        let mut pending = vec![(source.to_string(), position)];
        while let Some((current, before)) = pending.pop() {
            for (target, at) in self.imports.get(&current).into_iter().flatten() {
                if *at < before && visible.insert(target.clone()) {
                    pending.push((target.clone(), usize::MAX));
                }
            }
        }
        let visible = Rc::new(visible);
        self.reachable_cache
            .borrow_mut()
            .insert(key, visible.clone());
        visible
    }

    fn binding(
        &self,
        name: &str,
        scope: &str,
        source: &str,
        position: usize,
        completion: Option<&(String, usize, Visible)>,
    ) -> Option<Found> {
        let visible = self.reachable(source, position);
        let mut contexts = vec![(source.to_string(), position, visible.clone())];
        if let Some(c) = completion {
            contexts.push(c.clone());
        }
        let absolute = name.starts_with("::");
        let name = name.strip_prefix("::").unwrap_or(name);
        let mut scopes: Vec<String> = if absolute {
            vec![String::new()]
        } else {
            vec![]
        };
        let mut current = scope;
        while !absolute && !current.is_empty() {
            scopes.push(current.to_string());
            current = parent_scope(current);
        }
        if !absolute {
            scopes.push(String::new());
        }
        let empty = vec![];
        for (index, enclosing) in scopes.iter().enumerate() {
            let identity = join(enclosing, name);
            let all = self.bindings.get(&identity).unwrap_or(&empty);
            let mut candidates: Vec<(String, Binding)> = all
                .iter()
                .filter(|(file, b)| {
                    !((absolute || name.contains("::")) && b.implicit_anonymous)
                        && visible.contains(file)
                        && b.visible_at(file, source, position)
                })
                .cloned()
                .collect();
            if all.iter().any(|(file, b)| {
                file == source
                    && !b.local
                    && b.start > position
                    && self.class_scopes.contains(&b.scope)
            }) {
                return None;
            }
            if candidates.is_empty() && name.contains("::") {
                let prefix = join(enclosing, name.split("::").next().unwrap_or(""));
                if self
                    .bindings
                    .get(&prefix)
                    .into_iter()
                    .flatten()
                    .any(|(file, b)| visible.contains(file) && b.visible_at(file, source, position))
                {
                    return None;
                }
            }
            if candidates.is_empty() && !absolute && !name.contains("::") {
                for (file, directive) in self.directives.get(enclosing).into_iter().flatten() {
                    if !visible.contains(file)
                        || (if file != source {
                            directive.local
                        } else {
                            !(directive.start <= position && position < directive.end)
                        })
                    {
                        continue;
                    }
                    let namespace = directive
                        .target
                        .strip_prefix("::")
                        .unwrap_or(&directive.target);
                    let prefixes: Vec<String> = if directive.target.starts_with("::") {
                        vec![String::new()]
                    } else {
                        scopes[index..].to_vec()
                    };
                    for prefix in prefixes {
                        let qualified = join(&prefix, namespace);
                        if self.namespaces.contains(&qualified) {
                            candidates.extend(
                                self.bindings
                                    .get(&format!("{qualified}::{name}"))
                                    .into_iter()
                                    .flatten()
                                    .filter(|(f, b)| {
                                        visible.contains(f) && b.visible_at(f, source, position)
                                    })
                                    .cloned(),
                            );
                            break;
                        }
                    }
                }
            }
            if candidates.is_empty() {
                continue;
            }
            // A block declaration shadows enclosing declarations, including
            // unknown aliases.
            let depth_of = |file: &str, b: &Binding| if file == source { b.block } else { 0 };
            let depth = candidates
                .iter()
                .map(|(f, b)| depth_of(f, b))
                .max()
                .unwrap_or(0);
            candidates.retain(|(f, b)| depth_of(f, b) == depth);
            if candidates.iter().any(|(_, b)| b.alias) {
                return (candidates.len() == 1).then(|| {
                    let (file, b) = candidates.remove(0);
                    Found::Alias(file, b)
                });
            }
            let mut targets: BTreeSet<&String> = BTreeSet::new();
            for (_, b) in &candidates {
                targets.extend(
                    self.types
                        .get(&join(&b.scope, &b.name))
                        .into_iter()
                        .flatten(),
                );
            }
            let mut complete = BTreeSet::new();
            for nid in targets {
                let Some(definition) = self.nodes.get(nid) else {
                    continue;
                };
                let qualified = definition["_cpp_qualified"].as_str().unwrap_or("");
                let mut definitions = vec![];
                for (file, binding) in self.bindings.get(qualified).into_iter().flatten() {
                    if !binding.complete {
                        continue;
                    }
                    if contexts.iter().any(|(at_source, at, reachable)| {
                        reachable.contains(file) && (file != at_source || binding.start <= *at)
                    }) {
                        definitions.push(file);
                    }
                }
                if definitions.len() == 1
                    && Some(definitions[0].as_str()) == definition["source_file"].as_str()
                {
                    complete.insert(nid.clone());
                }
            }
            return (complete.len() == 1).then(|| Found::Type(complete.pop_first().unwrap()));
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn expand(
        &self,
        name: &str,
        scope: &str,
        source: &str,
        position: usize,
        seen: &BTreeSet<(String, usize)>,
        depth: usize,
        completion: Option<&(String, usize, Visible)>,
    ) -> Option<(String, String)> {
        // Static expansion is capped at 32 hops.
        if depth >= 32 {
            return None;
        }
        let name = QUALIFIERS.replace_all(name, "");
        let name = name.trim();
        let reference = if name.ends_with('&') { "&" } else { "" };
        let name = TRAILING_REFERENCE.replace(name, "");
        let name = name.trim();
        if let Some(smart) = SMART.captures(name) {
            if !name.starts_with("::") && self.shadowed_prefix("std", scope, source, position) {
                return None;
            }
            let pointee = self.expand(
                &smart[1],
                scope,
                source,
                position,
                seen,
                depth + 1,
                completion,
            )?;
            return pointee
                .1
                .is_empty()
                .then(|| (pointee.0, format!("smart{reference}")));
        }
        let shaped = SHAPED.captures(name)?;
        let shape = SPACE.replace_all(&shaped[2], "").into_owned();
        match self.binding(&shaped[1], scope, source, position, completion)? {
            Found::Type(nid) => Some((nid, format!("{shape}{reference}"))),
            Found::Alias(file, alias) => {
                let key = (file.clone(), alias.start);
                if seen.contains(&key) || alias.target.is_empty() {
                    return None;
                }
                let mut seen = seen.clone();
                seen.insert(key);
                let target = self.expand(
                    &alias.target,
                    &alias.scope,
                    &file,
                    alias.start,
                    &seen,
                    depth + 1,
                    completion,
                )?;
                if !shape.is_empty() && target.1 == "smart" {
                    return None;
                }
                Some((target.0, format!("{}{shape}{reference}", target.1)))
            }
        }
    }

    /// The class a declared type names, when the access operator fits its
    /// shape: `.` on a value or reference, `->` on a pointer or a standard
    /// smart pointer. `use_source`/`use_position` is the call site, where a
    /// forward-declared type may already be complete.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve(
        &self,
        name: &str,
        scope: &str,
        source: &str,
        position: usize,
        operator: &str,
        use_site: Option<(&str, usize)>,
    ) -> Option<String> {
        let completion = match use_site {
            Some((s, p)) => (s.to_string(), p, self.reachable(s, p)),
            None => (
                source.to_string(),
                position,
                self.reachable(source, position),
            ),
        };
        let target = self.expand(
            name,
            scope,
            source,
            position,
            &BTreeSet::new(),
            0,
            Some(&completion),
        )?;
        let shape = target.1.trim_end_matches('&');
        ((operator == "." && shape.is_empty())
            || (operator == "->" && matches!(shape, "*" | "smart")))
        .then_some(target.0)
    }

    /// Whether an enclosing scope declares `prefix` (a local `std`).
    pub fn shadowed_prefix(
        &self,
        prefix: &str,
        scope: &str,
        source: &str,
        position: usize,
    ) -> bool {
        let visible = self.reachable(source, position);
        let mut scope = scope;
        while !scope.is_empty() {
            if self
                .bindings
                .get(&format!("{scope}::{prefix}"))
                .into_iter()
                .flatten()
                .any(|(file, b)| {
                    visible.contains(file)
                        && (if file != source {
                            !b.local
                        } else {
                            (b.start <= position && position < b.end)
                                || (!b.local && self.class_scopes.contains(&b.scope))
                        })
                })
            {
                return true;
            }
            scope = parent_scope(scope);
        }
        false
    }

    /// `is_alias`: an unresolved lexical alias must not become an unrelated
    /// cross-repo class.
    pub fn is_alias(&self, name: &str, scope: &str, source: &str, position: usize) -> bool {
        let visible = self.reachable(source, position);
        let mut scope = scope;
        loop {
            let identity = join(scope, name);
            if self
                .bindings
                .get(&identity)
                .into_iter()
                .flatten()
                .any(|(file, b)| {
                    b.alias
                        && visible.contains(file)
                        && (if file != source {
                            !b.local
                        } else {
                            (b.start <= position && position < b.end)
                                || (!b.local && self.class_scopes.contains(&b.scope))
                        })
                })
            {
                return true;
            }
            if scope.is_empty() {
                return false;
            }
            scope = parent_scope(scope);
        }
    }

    /// `member_owner`: the class along `type_nid` and its non-virtual bases
    /// that declares `name` as a field (`kind == "field"`) or as a single
    /// member function.
    pub fn member_owner(&self, type_nid: &str, name: &str, kind: &str) -> Owner {
        self.member_owner_in(type_nid, name, kind, &BTreeSet::new())
    }

    fn member_owner_in(
        &self,
        type_nid: &str,
        name: &str,
        kind: &str,
        seen: &BTreeSet<String>,
    ) -> Owner {
        if seen.contains(type_nid) || seen.len() >= 32 {
            return Owner::Unknown;
        }
        let key = (
            type_nid.to_string(),
            name.to_string(),
            kind.to_string(),
            32 - seen.len(),
        );
        if let Some(hit) = self.member_cache.borrow().get(&key) {
            return hit.clone();
        }
        let result = self.member_owner_uncached(type_nid, name, kind, seen);
        self.member_cache.borrow_mut().insert(key, result.clone());
        result
    }

    fn member_owner_uncached(
        &self,
        type_nid: &str,
        name: &str,
        kind: &str,
        seen: &BTreeSet<String>,
    ) -> Owner {
        let Some(node) = self.nodes.get(type_nid) else {
            return Owner::Unknown;
        };
        let Some(facts) = node.get("_cpp_lookup").filter(|f| f.is_object()) else {
            return Owner::Unknown;
        };
        if facts["members"]
            .as_array()
            .is_some_and(|m| m.iter().any(|v| v.as_str() == Some(name)))
        {
            let declared = if kind == "field" {
                node["_cpp_fields"].get(name).is_some()
            } else {
                facts["methods"][name].as_i64() == Some(1)
            };
            return if declared {
                Owner::Found(type_nid.to_string())
            } else {
                Owner::Unknown
            };
        }
        let qualified = node["_cpp_qualified"].as_str().unwrap_or("");
        let scope = parent_scope(qualified);
        let source = node["source_file"].as_str().unwrap_or("");
        let mut owners = vec![];
        let mut inner = seen.clone();
        inner.insert(type_nid.to_string());
        for base in facts["bases"].as_array().into_iter().flatten() {
            let parent = if crate::build::truthy(&base["virtual"]) {
                None
            } else {
                self.resolve(
                    base["type"].as_str().unwrap_or(""),
                    scope,
                    source,
                    base["position"].as_u64().unwrap_or(0) as usize,
                    ".",
                    None,
                )
            };
            let Some(parent) = parent else {
                return Owner::Unknown;
            };
            match self.member_owner_in(&parent, name, kind, &inner) {
                Owner::Unknown => return Owner::Unknown,
                Owner::Found(owner) => owners.push(owner),
                Owner::Absent => {}
            }
        }
        match owners.len() {
            0 => Owner::Absent,
            1 => Owner::Found(owners.remove(0)),
            _ => Owner::Unknown,
        }
    }

    /// A node of the lookup, by id.
    pub fn node(&self, id: &str) -> Option<&Value> {
        self.nodes.get(id)
    }
}
