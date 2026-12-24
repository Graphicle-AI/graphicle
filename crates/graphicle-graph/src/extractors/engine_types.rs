// Adapted from Graphify 0.9.132 (2229fd58), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/engine.py, graphify/extractors/python_scope.py
//! Type, annotation and receiver helpers from the pinned generic engine.
use super::base::{make_id, read_text};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::LazyLock,
};
use tree_sitter::Node;
pub type TypeRefs = Vec<(String, String)>;
pub type CsharpRefs = Vec<(String, String, bool, String)>;
pub static SETS: LazyLock<BTreeMap<String, BTreeSet<String>>> = LazyLock::new(|| {
    let v: serde_json::Value = serde_json::from_str(include_str!("../assets/engine/sets.json"))
        .expect("pinned engine sets");
    v.as_object()
        .unwrap()
        .iter()
        .filter_map(|(k, v)| {
            v.as_array()
                .filter(|a| a.iter().all(serde_json::Value::is_string))
                .map(|a| {
                    (
                        k.clone(),
                        a.iter().map(|v| v.as_str().unwrap().to_string()).collect(),
                    )
                })
        })
        .collect()
});
pub fn set(name: &str) -> &'static BTreeSet<String> {
    &SETS[name]
}
/// Symbol ids at or above this are not tabled (ERROR is `u16::MAX`).
const KIND_TABLE_LIMIT: usize = 4096;
/// Per grammar (by its language pointer), kind names by kind id.
type KindTables = Vec<(usize, Vec<Option<&'static str>>)>;
std::thread_local! {
    /// Kind names already read on this thread, per grammar and kind id.
    /// `Node::kind` measures and UTF-8-validates the grammar's C string on
    /// every call, and extraction asks for the kind of most nodes several times.
    static KIND_NAMES: std::cell::RefCell<KindTables> =
        const { std::cell::RefCell::new(Vec::new()) };
}
/// `Node::kind`, remembered per grammar and kind id.
pub trait KindName {
    fn kind_name(&self) -> &'static str;
}
impl KindName for Node<'_> {
    #[inline]
    fn kind_name(&self) -> &'static str {
        let id = self.kind_id() as usize;
        if id >= KIND_TABLE_LIMIT {
            return leak_kind(self.kind());
        }
        // SAFETY: `ts_node_language` only reads the node's tree pointer.
        let language = unsafe { tree_sitter::ffi::ts_node_language(self.into_raw()) } as usize;
        KIND_NAMES.with(|tables| {
            let mut tables = tables.borrow_mut();
            let at = match tables.iter().position(|(l, _)| *l == language) {
                Some(at) => at,
                None => {
                    tables.push((language, Vec::new()));
                    tables.len() - 1
                }
            };
            let table = &mut tables[at].1;
            if let Some(Some(name)) = table.get(id) {
                debug_assert_eq!(*name, self.kind());
                return *name;
            }
            let name = leak_kind(self.kind());
            if table.len() <= id {
                table.resize(id + 1, None);
            }
            table[id] = Some(name);
            name
        })
    }
}
/// A process-lifetime copy of a kind name (each grammar has a bounded set).
fn leak_kind(kind: &str) -> &'static str {
    static NAMES: LazyLock<std::sync::Mutex<BTreeSet<&'static str>>> =
        LazyLock::new(Default::default);
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(name) = names.get(kind) {
        return name;
    }
    let name: &'static str = Box::leak(kind.to_owned().into_boxed_str());
    names.insert(name);
    name
}
pub fn children(n: Node<'_>) -> Vec<Node<'_>> {
    n.children(&mut n.walk()).collect()
}
pub fn named(n: Node<'_>) -> Vec<Node<'_>> {
    n.named_children(&mut n.walk()).collect()
}
pub fn first_child<'a>(n: Node<'a>, kinds: &[&str]) -> Option<Node<'a>> {
    children(n)
        .into_iter()
        .find(|c| kinds.contains(&c.kind_name()))
}
fn role(generic: bool) -> String {
    if generic { "generic_arg" } else { "type" }.into()
}
fn push(out: &mut TypeRefs, name: String, generic: bool) {
    if !name.is_empty() {
        out.push((name, role(generic)));
    }
}
fn python_noise(name: &str) -> bool {
    set("_PYTHON_TYPE_CONTAINERS").contains(name) || set("_PYTHON_ANNOTATION_NOISE").contains(name)
}
/// `_collect_python_type_param_names` (Graphify 0.9.125, c341a42f): the
/// names a PEP 695 type-parameter list declares (`T`, `T: int`, `T = int`,
/// `*Ts`, `**P`).
fn first_named<'t>(n: Node<'t>) -> Option<Node<'t>> {
    named(n).into_iter().next()
}
fn python_type_param_names(list: Option<Node<'_>>, source: &[u8], names: &mut HashSet<String>) {
    let Some(list) = list else { return };

    for child in children(list) {
        let node = if child.kind_name() == "type" {
            match first_named(child) {
                Some(n) => n,
                None => continue,
            }
        } else {
            child
        };
        let ident = match node.kind_name() {
            "identifier" => Some(node),
            "constrained_type" | "default_type" => {
                let first = first_named(node);
                let first = match first {
                    Some(f) if f.kind_name() == "type" => first_named(f),
                    other => other,
                };
                first.filter(|f| f.kind_name() == "identifier")
            }
            "splat_type" | "dictionary_splat_type" => first_child(node, &["identifier"]),
            _ => None,
        };
        if let Some(ident) = ident {
            let name = read_text(ident, source);
            if !name.is_empty() {
                names.insert(name);
            }
        }
    }
}
/// `_python_type_parameters_in_scope` (Graphify 0.9.125, c341a42f, #5682):
/// the PEP 695 generic type parameters visible at `node` (its functions,
/// classes and `type` aliases). A type named by one is the parameter, not a
/// class of the same name.
pub fn python_type_parameters_in_scope(node: Node<'_>, source: &[u8]) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut scope = Some(node);
    while let Some(n) = scope {
        match n.kind_name() {
            "function_definition" | "class_definition" => {
                let list = n
                    .child_by_field_name("type_parameters")
                    .or_else(|| first_child(n, &["type_parameter"]));
                python_type_param_names(list, source, &mut names);
            }
            "type_alias_statement" => {
                if let Some(left) = n.child_by_field_name("left") {
                    let inner = first_child(left, &["generic_type"]).unwrap_or(left);
                    python_type_param_names(
                        first_child(inner, &["type_parameter"]),
                        source,
                        &mut names,
                    );
                }
            }
            _ => {}
        }
        scope = n.parent();
    }
    names
}
/// `_python_collect_type_refs`: a type annotation's type names with their
/// role; a PEP 695 type parameter in scope is none (Graphify 0.9.125).
pub fn python_collect_type_refs(
    node: Option<Node<'_>>,
    source: &[u8],
    generic: bool,
    out: &mut TypeRefs,
) {
    out.extend(
        python_collect_written_type_refs(node, source, generic)
            .into_iter()
            .map(|(name, role)| (python_name_tail(&name).to_string(), role)),
    );
}
/// [`python_collect_type_refs`] with each name as written: `mod.Response`
/// keeps its module path (`_PythonQualifiedName`, Graphify 0.9.133, #6176).
pub fn python_collect_written_type_refs(
    node: Option<Node<'_>>,
    source: &[u8],
    generic: bool,
) -> TypeRefs {
    let mut out = vec![];
    if let Some(n) = node {
        let skip = python_type_parameters_in_scope(n, source);
        python_collect_type_refs_with(node, source, generic, &mut out, &skip);
    }
    out
}
/// The last segment of a dotted Python name.
fn python_name_tail(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or("")
}
fn python_collect_type_refs_with(
    node: Option<Node<'_>>,
    source: &[u8],
    generic: bool,
    out: &mut TypeRefs,
    skip: &HashSet<String>,
) {
    let Some(node) = node else { return };
    match node.kind_name() {
        "identifier" => {
            let name = read_text(node, source);
            if !python_noise(&name) && !skip.contains(&name) {
                push(out, name, generic)
            }
        }
        "attribute" => {
            let name = read_text(node, source);
            let tail = python_name_tail(&name);
            if !tail.is_empty() && !python_noise(tail) {
                push(out, name, generic)
            }
        }
        "generic_type" => {
            for c in children(node) {
                match c.kind_name() {
                    "identifier" => {
                        let name = read_text(c, source);
                        if !python_noise(&name) && !skip.contains(&name) {
                            push(out, name, generic)
                        }
                    }
                    "type_parameter" => {
                        for sub in named(c) {
                            python_collect_type_refs_with(Some(sub), source, true, out, skip)
                        }
                    }
                    _ => {}
                }
            }
        }
        "subscript" => {
            // The value is walked with the outer role and the other named
            // children as generic arguments. Before Graphify 0.9.106 (#5113)
            // the value was walked a second time as its own generic argument
            // (`mod.MyBox[Foo]` gave MyBox as both type and generic_arg),
            // because py-tree-sitter's `c is value` never matched.
            let value = node.child_by_field_name("value");
            python_collect_type_refs_with(value, source, generic, out, skip);
            for c in named(node) {
                if Some(c) == value {
                    continue;
                }
                python_collect_type_refs_with(Some(c), source, true, out, skip)
            }
        }
        "type" => {
            for c in named(node) {
                python_collect_type_refs_with(Some(c), source, generic, out, skip)
            }
        }
        _ => {
            if node.is_named() {
                for c in named(node) {
                    python_collect_type_refs_with(Some(c), source, generic, out, skip)
                }
            }
        }
    }
}
/// Declared-name groups: plain id -> the distinct names minting it.
pub type NameGroups = BTreeMap<String, BTreeSet<String>>;
const CSHARP_TYPE_DECLARATIONS: &[&str] = &[
    "class_declaration",
    "interface_declaration",
    "enum_declaration",
    "struct_declaration",
    "record_declaration",
];
/// `_csharp_type_name_for_id` (#4249): a generic type's id folds its arity
/// in (`` Effect`1 ``); arity 0 is the bare name.
pub fn csharp_type_name_for_id(node: Node<'_>, class_name: &str) -> String {
    let arity = children(node)
        .into_iter()
        .filter(|c| c.kind_name() == "type_parameter_list")
        .flat_map(children)
        .filter(|p| matches!(p.kind_name(), "type_parameter" | "identifier"))
        .count();
    if arity > 0 {
        format!("{class_name}`{arity}")
    } else {
        class_name.to_string()
    }
}
/// `_csharp_namespace_name`.
fn csharp_namespace_name(node: Node<'_>, source: &[u8]) -> String {
    if let Some(name) = node.child_by_field_name("name") {
        return read_text(name, source).trim().to_string();
    }
    children(node)
        .into_iter()
        .find(|c| matches!(c.kind_name(), "identifier" | "qualified_name"))
        .map(|c| read_text(c, source).trim().to_string())
        .unwrap_or_default()
}
/// `_csharp_pre_scan_name_collisions` (0.9.90, #4415): C# names that differ
/// only by `_` or case (`Action()`/`_Action()`, `Pair`/`_Pair`) mint one id,
/// so the second declaration was dropped. Returns `(type_groups,
/// member_groups)` for the ids two or more distinct names share; types keyed
/// as the walk mints them, members (methods, properties, enum members) under
/// their type's final (already salted) id. Overloads are one name. The third
/// value is every member's plain id, which a constructor's id must not take
/// (a member may be spelled like its type in another case; Graphify 0.9.104,
/// #5054).
pub fn csharp_pre_scan_name_collisions(
    root: Node<'_>,
    source: &[u8],
    stem: &str,
) -> (NameGroups, NameGroups, BTreeSet<String>) {
    /// Declarations by (namespace, enclosing type names), in walk order.
    type Scopes<'a> = Vec<((String, Vec<String>), Vec<(Node<'a>, String)>)>;
    fn visit<'a>(
        n: Node<'a>,
        ns: &[String],
        owners: &[String],
        source: &[u8],
        scopes: &mut Scopes<'a>,
    ) {
        let mut scoped = ns.to_vec();
        for c in children(n) {
            let kind = c.kind_name();
            if kind == "namespace_declaration" {
                let name = csharp_namespace_name(c, source);
                if let Some(body) = c.child_by_field_name("body") {
                    let mut inner = scoped.clone();
                    if !name.is_empty() {
                        inner.push(name);
                    }
                    visit(body, &inner, owners, source, scopes);
                }
            } else if kind == "file_scoped_namespace_declaration" {
                // Applies to the rest of the file, as in the walk.
                let name = csharp_namespace_name(c, source);
                if !name.is_empty() {
                    scoped.push(name);
                }
            } else if CSHARP_TYPE_DECLARATIONS.contains(&kind) {
                let name = c
                    .child_by_field_name("name")
                    .map(|n| read_text(n, source))
                    .unwrap_or_default();
                if !name.is_empty() {
                    let key = (scoped.join("."), owners.to_vec());
                    match scopes.iter_mut().find(|(k, _)| *k == key) {
                        Some((_, decls)) => decls.push((c, name.clone())),
                        None => scopes.push((key, vec![(c, name.clone())])),
                    }
                    // A nested type's id is qualified by its enclosing type
                    // (Graphify 0.9.110, #5185).
                    let mut inner = owners.to_vec();
                    inner.push(csharp_type_name_for_id(c, &name));
                    visit(c, &scoped, &inner, source, scopes);
                }
            } else if kind == "declaration_list" || kind.starts_with("preproc_") {
                visit(c, &scoped, owners, source, scopes);
            }
        }
    }
    fn members(n: Node<'_>, type_id: &str, source: &[u8], out: &mut NameGroups) {
        for c in children(n) {
            let kind = c.kind_name();
            if matches!(
                kind,
                "method_declaration" | "property_declaration" | "enum_member_declaration"
            ) {
                let name = c
                    .child_by_field_name("name")
                    .map(|n| read_text(n, source))
                    .unwrap_or_default();
                if !name.is_empty() {
                    out.entry(make_id([type_id, name.as_str()]))
                        .or_default()
                        .insert(name);
                }
            } else if matches!(kind, "declaration_list" | "enum_member_declaration_list")
                || kind.starts_with("preproc_")
            {
                members(c, type_id, source, out);
            }
        }
    }
    let mut scopes: Scopes<'_> = vec![];
    visit(root, &[], &[], source, &mut scopes);
    // Outer scopes first (a stable sort keeps walk order within a depth), so
    // an enclosing type's final id is known before its nested types'.
    scopes.sort_by_key(|((_, owners), _)| owners.len());
    let mut types = NameGroups::new();
    let mut owner_ids: std::collections::HashMap<(String, Vec<String>), String> =
        std::collections::HashMap::new();
    let mut decls = vec![];
    for ((namespace, owners), declarations) in scopes {
        let parent = owner_ids.get(&(namespace.clone(), owners.clone())).cloned();
        let mut names_by_id = NameGroups::new();
        let mut proposed = vec![];
        for (decl, name) in declarations {
            let type_name = csharp_type_name_for_id(decl, &name);
            let plain = match &parent {
                Some(parent) => make_id([parent.as_str(), type_name.as_str()]),
                None => make_id([stem, namespace.as_str(), type_name.as_str()]),
            };
            names_by_id
                .entry(plain.clone())
                .or_default()
                .insert(name.clone());
            proposed.push((decl, plain, name, type_name));
        }
        types.extend(
            names_by_id
                .into_iter()
                .filter(|(_, names)| names.len() >= 2),
        );
        for (decl, plain, name, type_name) in proposed {
            let mut key = owners.clone();
            key.push(type_name);
            owner_ids.insert(
                (namespace.clone(), key),
                python_underscore_salted_nid(&plain, &name, &types),
            );
            decls.push((decl, plain, name));
        }
    }
    let mut member_names = NameGroups::new();
    for (decl, plain, name) in decls {
        let type_id = python_underscore_salted_nid(&plain, &name, &types);
        members(decl, &type_id, source, &mut member_names);
    }
    let member_ids = member_names.keys().cloned().collect();
    member_names.retain(|_, names| names.len() >= 2);
    (types, member_names, member_ids)
}
pub fn csharp_pre_scan_interfaces(root: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if n.kind_name() == "interface_declaration"
            && let Some(name) = n.child_by_field_name("name")
        {
            let name = read_text(name, source);
            if !name.is_empty() {
                out.insert(name);
            }
        }
        stack.extend(children(n));
    }
    out
}
pub fn csharp_classify_base<'a>(name: &str, interfaces: &BTreeSet<String>) -> &'a str {
    if interfaces.contains(name)
        || (name.starts_with('I') && name.chars().nth(1).is_some_and(char::is_uppercase))
    {
        "implements"
    } else {
        "inherits"
    }
}
pub fn csharp_type_parameters_in_scope(node: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut scope = Some(node);
    while let Some(n) = scope {
        if set("_CSHARP_TYPE_PARAMETER_SCOPE_DECLARATIONS").contains(n.kind_name()) {
            for c in children(n)
                .into_iter()
                .filter(|c| c.kind_name() == "type_parameter_list")
            {
                for param in children(c) {
                    let name = match param.kind_name() {
                        "type_parameter" => first_child(param, &["identifier"]),
                        "identifier" => Some(param),
                        _ => None,
                    };
                    if let Some(name) = name {
                        let name = read_text(name, source);
                        if !name.is_empty() {
                            out.insert(name);
                        }
                    }
                }
            }
        }
        scope = n.parent();
    }
    out
}
pub fn csharp_collect_type_refs(
    node: Option<Node<'_>>,
    source: &[u8],
    generic: bool,
    out: &mut CsharpRefs,
    skip: Option<&BTreeSet<String>>,
) {
    let Some(node) = node else { return };
    let local;
    let skip = match skip {
        Some(s) => s,
        None => {
            local = csharp_type_parameters_in_scope(node, source);
            &local
        }
    };
    match node.kind_name() {
        "predefined_type" => {}
        "identifier" => {
            let name = read_text(node, source);
            if !name.is_empty() && !skip.contains(&name) {
                out.push((name, role(generic), false, String::new()));
            }
        }
        "qualified_name" => {
            let raw = read_text(node, source);
            let (prefix, name) = raw.rsplit_once('.').unwrap_or(("", &raw));
            let name = name.split('<').next().unwrap_or("");
            if !name.is_empty() && !skip.contains(name) {
                out.push((name.into(), role(generic), true, prefix.into()));
            }
        }
        "generic_name" => {
            if let Some(n) = node
                .child_by_field_name("name")
                .or_else(|| first_child(node, &["identifier"]))
            {
                let raw = read_text(n, source);
                let (prefix, name) = raw.rsplit_once('.').unwrap_or(("", &raw));
                let qualified = n.kind_name() == "qualified_name";
                if !name.is_empty() && !skip.contains(name) {
                    out.push((
                        name.into(),
                        role(generic),
                        qualified,
                        if qualified {
                            prefix.into()
                        } else {
                            String::new()
                        },
                    ));
                }
            }
            for args in children(node)
                .into_iter()
                .filter(|c| c.kind_name() == "type_argument_list")
            {
                for arg in named(args) {
                    csharp_collect_type_refs(Some(arg), source, true, out, Some(skip));
                }
            }
        }
        "tuple_type" => {
            // A named tuple's element name is a variable, not a type. Traverse
            // only each tuple_element's `type` field (#3796).
            for element in children(node)
                .into_iter()
                .filter(|c| c.kind_name() == "tuple_element")
            {
                csharp_collect_type_refs(
                    element.child_by_field_name("type"),
                    source,
                    generic,
                    out,
                    Some(skip),
                );
            }
        }
        _ => {
            if node.is_named() {
                for c in named(node) {
                    csharp_collect_type_refs(Some(c), source, generic, out, Some(skip))
                }
            }
        }
    }
}
pub fn csharp_attribute_names(node: Node<'_>, source: &[u8]) -> Vec<(String, bool, String)> {
    let skip = csharp_type_parameters_in_scope(node, source);
    let mut out = vec![];
    for list in children(node)
        .into_iter()
        .filter(|c| c.kind_name() == "attribute_list")
    {
        for attr in children(list)
            .into_iter()
            .filter(|c| c.kind_name() == "attribute")
        {
            if let Some(n) = attr
                .child_by_field_name("name")
                .or_else(|| first_child(attr, &["identifier", "qualified_name"]))
            {
                let raw = read_text(n, source);
                let (prefix, name) = raw.rsplit_once('.').unwrap_or(("", &raw));
                let qualified = n.kind_name() == "qualified_name";
                if !name.is_empty() && !skip.contains(name) {
                    out.push((
                        name.into(),
                        qualified,
                        if qualified {
                            prefix.into()
                        } else {
                            String::new()
                        },
                    ));
                }
            }
        }
    }
    out
}
pub fn java_type_parameters_in_scope(node: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut scope = Some(node);
    while let Some(n) = scope {
        if set("_JAVA_TYPE_PARAMETER_SCOPE_DECLARATIONS").contains(n.kind_name())
            && let Some(params) = n.child_by_field_name("type_parameters")
        {
            for param in children(params)
                .into_iter()
                .filter(|c| c.kind_name() == "type_parameter")
            {
                if let Some(n) = first_child(param, &["type_identifier"]) {
                    out.insert(read_text(n, source));
                }
            }
        }
        scope = n.parent();
    }
    out
}
pub fn java_collect_type_refs(
    node: Option<Node<'_>>,
    source: &[u8],
    generic: bool,
    out: &mut TypeRefs,
    skip: Option<&BTreeSet<String>>,
    preserve_qualified: bool,
) {
    let Some(node) = node else { return };
    let local;
    let skip = match skip {
        Some(s) => s,
        None => {
            local = java_type_parameters_in_scope(node, source);
            &local
        }
    };
    match node.kind_name() {
        "integral_type" | "floating_point_type" | "boolean_type" | "void_type" => {}
        "type_identifier" => {
            let name = read_text(node, source);
            if !skip.contains(&name) && !set("_JAVA_BUILTIN_TYPES").contains(&name) {
                push(out, name, generic)
            }
        }
        "scoped_type_identifier" => {
            let raw = read_text(node, source);
            let simple = raw.rsplit('.').next().unwrap_or("");
            if !set("_JAVA_BUILTIN_TYPES").contains(simple) {
                push(
                    out,
                    if preserve_qualified {
                        raw.clone()
                    } else {
                        simple.into()
                    },
                    generic,
                )
            }
        }
        "generic_type" => {
            if let Some(c) = first_child(node, &["type_identifier", "scoped_type_identifier"]) {
                let raw = read_text(c, source);
                let simple = raw.rsplit('.').next().unwrap_or("");
                if !set("_JAVA_BUILTIN_TYPES").contains(simple)
                    && (c.kind_name() == "scoped_type_identifier" || !skip.contains(simple))
                {
                    push(
                        out,
                        if preserve_qualified && c.kind_name() == "scoped_type_identifier" {
                            raw.clone()
                        } else {
                            simple.into()
                        },
                        generic,
                    );
                }
            }
            for args in children(node)
                .into_iter()
                .filter(|c| c.kind_name() == "type_arguments")
            {
                for c in named(args) {
                    java_collect_type_refs(
                        Some(c),
                        source,
                        true,
                        out,
                        Some(skip),
                        preserve_qualified,
                    )
                }
            }
        }
        _ => {
            if node.is_named() {
                for c in named(node) {
                    java_collect_type_refs(
                        Some(c),
                        source,
                        generic,
                        out,
                        Some(skip),
                        preserve_qualified,
                    )
                }
            }
        }
    }
}
pub fn java_receiver_type_name(node: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    let node = node?;
    let name = match node.kind_name() {
        "type_identifier" => read_text(node, source),
        // The whole qualified name (`Outer.Builder`), resolved against the
        // owner chain (Graphify 0.9.110, #5185).
        "scoped_type_identifier" => read_text(node, source),
        "generic_type" => {
            return java_receiver_type_name(
                first_child(node, &["type_identifier", "scoped_type_identifier"]),
                source,
            );
        }
        _ => return None,
    };
    (!name.is_empty()
        && !set("_JAVA_BUILTIN_TYPES").contains(&name)
        && !java_type_parameters_in_scope(node, source).contains(&name))
    .then_some(name)
}
pub fn java_declarator_names(node: Node<'_>, source: &[u8]) -> Vec<String> {
    children(node)
        .into_iter()
        .filter(|n| n.kind_name() == "variable_declarator")
        .filter_map(|n| n.child_by_field_name("name"))
        .map(|n| read_text(n, source))
        .filter(|s| !s.is_empty())
        .collect()
}
/// `_java_receiver_chain` (0.9.88, #4304): a receiver that is itself an
/// expression, described for the resolver to type from declared return types.
/// `new T()` / `(T) x` -> `["type", "T"]`, `f()` -> `["call", "f", null]`,
/// `x.f()` -> `["call", "f", <x>]`, and the leaves `["this"]`, `["super"]`,
/// `["name", "x"]`. None when any part is something else.
pub fn java_receiver_chain(node: Option<Node<'_>>, source: &[u8], depth: usize) -> Option<Value> {
    let node = node?;
    if depth > 16 {
        return None;
    }
    match node.kind_name() {
        "parenthesized_expression" => {
            let inner = named(node)
                .into_iter()
                .filter(|c| c.kind_name() != "comment")
                .collect::<Vec<_>>();
            if inner.len() == 1 {
                java_receiver_chain(Some(inner[0]), source, depth + 1)
            } else {
                None
            }
        }
        "object_creation_expression" | "cast_expression" => {
            java_receiver_type_name(node.child_by_field_name("type"), source)
                .map(|name| json!(["type", name]))
        }
        kind @ ("this" | "super") => Some(json!([kind])),
        "identifier" => Some(json!(["name", read_text(node, source)])),
        // `demo.Box<String>::open` (Graphify 0.9.129, #5924).
        "scoped_type_identifier" => Some(json!(["type", read_text(node, source)])),
        "field_access" => {
            let owner = node.child_by_field_name("object");
            let field = node.child_by_field_name("field");
            match (owner, field) {
                (Some(owner), Some(field)) if owner.kind_name() == "this" => Some(json!([
                    "name",
                    format!("this.{}", read_text(field, source))
                ])),
                // `Service.INSTANCE` (0.9.108, #5149): typed later, and only
                // when the object is a class name.
                (Some(owner), Some(field)) => {
                    let inner = java_receiver_chain(Some(owner), source, depth + 1)?;
                    Some(json!(["field", read_text(field, source), inner]))
                }
                _ => None,
            }
        }
        "method_invocation" => {
            let name = node.child_by_field_name("name")?;
            let inner = match node.child_by_field_name("object") {
                Some(receiver) => java_receiver_chain(Some(receiver), source, depth + 1)?,
                None => Value::Null,
            };
            // The argument count tells overloads apart when the resolver types
            // the next step from this call's return type (0.9.112, #5251).
            Some(json!([
                "call",
                read_text(name, source),
                inner,
                java_argc(node)
            ]))
        }
        _ => None,
    }
}
/// `_java_type_chain_leaf`: the `["name", x]` leaf of a receiver chain
/// replaced by x's declared type (`["type", T]`); a capitalized name nothing
/// declares is a type itself (`Foo.create().run()`). A field (one of
/// `field_names`, a `this.` name, or a lowercase name no local binds) stays
/// `["field_type", name]`, typed in its declaring class's context (Graphify
/// 0.9.110, #5185). None when x is an untyped local.
pub fn java_type_chain_leaf(
    chain: &Value,
    receiver_types: &BTreeMap<String, String>,
    bound: &BTreeSet<String>,
    field_names: &BTreeSet<String>,
) -> Option<Value> {
    match chain[0].as_str() {
        Some("call") => {
            if chain[2].is_null() {
                return Some(chain.clone());
            }
            let inner = java_type_chain_leaf(&chain[2], receiver_types, bound, field_names)?;
            let mut out = vec![json!("call"), chain[1].clone(), inner];
            out.extend(chain.as_array().into_iter().flatten().skip(3).cloned());
            Some(Value::Array(out))
        }
        // `["field", f, owner]` is kept only when the owner is a class name
        // nothing in scope shadows (`AuditLog Service; Service.INSTANCE` is
        // not the class, 0.9.108, #5149).
        Some("field") => {
            let owner = &chain[2];
            if owner[0] != "name" {
                return None;
            }
            let name = owner[1].as_str().unwrap_or("");
            if name.is_empty()
                || receiver_types.contains_key(name)
                || bound.contains(name)
                || !name.chars().next().is_some_and(char::is_uppercase)
            {
                return None;
            }
            Some(json!(["field", chain[1], ["type", name]]))
        }
        Some("name") => {
            let name = chain[1].as_str().unwrap_or("");
            let upper = name.chars().next().is_some_and(char::is_uppercase);
            if field_names.contains(name)
                || name.starts_with("this.")
                || (!bound.contains(name) && !receiver_types.contains_key(name) && !upper)
            {
                return Some(json!([
                    "field_type",
                    name.strip_prefix("this.").unwrap_or(name)
                ]));
            }
            if let Some(declared) = receiver_types.get(name).filter(|s| !s.is_empty()) {
                return Some(json!(["type", declared]));
            }
            upper.then(|| json!(["type", name]))
        }
        _ => Some(chain.clone()),
    }
}
/// Java declarations that are method scopes with parameters (Graphify
/// 0.9.131, #6132).
const JAVA_CALLABLE_DECLARATIONS: [&str; 3] = [
    "method_declaration",
    "constructor_declaration",
    "compact_constructor_declaration",
];
/// `_java_scope_parts` (Graphify 0.9.131, #6132): `(parameters, body)` of a
/// Java method scope. A field initializer value or an initializer block is
/// its own body and has no parameters.
pub fn java_scope_parts(scope: Node<'_>) -> (Option<Node<'_>>, Option<Node<'_>>) {
    if JAVA_CALLABLE_DECLARATIONS.contains(&scope.kind_name()) {
        (
            scope.child_by_field_name("parameters"),
            scope.child_by_field_name("body"),
        )
    } else {
        (None, Some(scope))
    }
}
/// `_java_in_anonymous_class` (Graphify 0.9.131, #6132): a member of an
/// anonymous class body, which the code creating the object already walks.
pub fn java_in_anonymous_class(member: Node<'_>) -> bool {
    member
        .parent()
        .filter(|b| b.kind_name() == "class_body")
        .and_then(|b| b.parent())
        .is_some_and(|p| p.kind_name() == "object_creation_expression")
}
/// The bodies whose members a nested type declares (Graphify 0.9.131,
/// #6132).
pub const JAVA_TYPE_BODIES: [&str; 4] = [
    "class_body",
    "interface_body",
    "enum_body_declarations",
    "annotation_type_body",
];
/// `_java_binding_names_at`: the names one Java node itself binds (not its
/// descendants).
fn java_binding_names_at(node: Node<'_>, source: &[u8]) -> Vec<String> {
    const NAMED: [&str; 6] = [
        "formal_parameter",
        "variable_declarator",
        "enhanced_for_statement",
        "resource",
        "catch_formal_parameter",
        "instanceof_expression",
    ];
    const LISTED: [&str; 3] = [
        "inferred_parameters",
        "record_pattern_component",
        "type_pattern",
    ];
    let kind = node.kind_name();
    if NAMED.contains(&kind) {
        node.child_by_field_name("name")
            .filter(|n| n.kind_name() == "identifier")
            .map(|n| vec![read_text(n, source)])
            .unwrap_or_default()
    } else if LISTED.contains(&kind) {
        children(node)
            .into_iter()
            .filter(|c| c.kind_name() == "identifier")
            .map(|c| read_text(c, source))
            .collect()
    } else {
        vec![]
    }
}
/// `_java_subtree_names` (Graphify 0.9.131, #6132): names in scope only
/// inside `node`: a lambda's parameters, or the fields of a type body (an
/// anonymous or local type walked in place).
pub fn java_subtree_names(node: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    if node.kind_name() == "lambda_expression" {
        let Some(params) = node.child_by_field_name("parameters") else {
            return found;
        };
        if params.kind_name() == "identifier" {
            found.insert(read_text(params, source));
            return found;
        }
        let mut stack = vec![params];
        while let Some(current) = stack.pop() {
            found.extend(java_binding_names_at(current, source));
            stack.extend(children(current));
        }
    } else if JAVA_TYPE_BODIES.contains(&node.kind_name()) {
        for member in children(node) {
            if matches!(
                member.kind_name(),
                "field_declaration" | "constant_declaration"
            ) {
                found.extend(java_declarator_names(member, source));
            }
        }
    }
    found
}
/// `_java_bound_names` (0.9.88, #4307): every name a Java method binds for
/// its whole body, typed or not: parameters, locals (`var` too), catch,
/// for-each, resource and pattern variables. A receiver outside this set
/// and the class's own fields can only be a field the class inherits. A
/// method of an anonymous or local class declared inside is a scope of its
/// own, and a lambda's parameters or a nested type body's fields are in
/// scope only inside it, where the call walk adds them (Graphify 0.9.131,
/// #6132).
pub fn java_bound_names(method: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let (params, body) = java_scope_parts(method);
    let mut stack = vec![params, body];
    while let Some(entry) = stack.pop() {
        let Some(node) = entry else { continue };
        let kind = node.kind_name();
        if matches!(kind, "method_declaration" | "constructor_declaration") {
            continue;
        }
        if kind == "lambda_expression" {
            stack.push(node.child_by_field_name("body"));
            continue;
        }
        if matches!(kind, "field_declaration" | "constant_declaration") {
            let mut cursor = node.walk();
            let values: Vec<_> = node
                .children_by_field_name("declarator", &mut cursor)
                .map(|d| d.child_by_field_name("value"))
                .collect();
            stack.extend(values);
            continue;
        }
        names.extend(java_binding_names_at(node, source));
        stack.extend(children(node).into_iter().map(Some));
    }
    names
}
pub fn java_lambda_parameters(node: Node<'_>, source: &[u8]) -> Vec<(String, Option<String>)> {
    let Some(params) = node.child_by_field_name("parameters") else {
        return vec![];
    };
    match params.kind_name() {
        "identifier" => vec![(read_text(params, source), None)],
        "inferred_parameters" => children(params)
            .into_iter()
            .filter(|c| c.kind_name() == "identifier")
            .map(|n| (read_text(n, source), None))
            .collect(),
        _ => children(params)
            .into_iter()
            .filter(|c| matches!(c.kind_name(), "formal_parameter" | "spread_parameter"))
            .filter_map(|p| {
                p.child_by_field_name("name").map(|n| {
                    (
                        read_text(n, source),
                        java_receiver_type_name(p.child_by_field_name("type"), source),
                    )
                })
            })
            .collect(),
    }
}
fn bind(
    types: &mut BTreeMap<String, String>,
    ambiguous: &mut BTreeSet<String>,
    name: String,
    type_name: Option<String>,
) {
    let Some(type_name) = type_name.filter(|s| !s.is_empty()) else {
        return;
    };
    if name.is_empty() || ambiguous.contains(&name) {
        return;
    }
    if types
        .get(&name)
        .is_some_and(|previous| previous != &type_name)
    {
        types.remove(&name);
        ambiguous.insert(name);
    } else {
        types.insert(name, type_name);
    }
}
pub fn java_method_receiver_types(
    node: Node<'_>,
    source: &[u8],
    fields: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut types = BTreeMap::new();
    let mut ambiguous = BTreeSet::new();
    // An initializer value or block is its own body, without parameters
    // (Graphify 0.9.131, #6132).
    let (params, body) = java_scope_parts(node);
    if let Some(params) = params {
        for p in children(params)
            .into_iter()
            .filter(|c| matches!(c.kind_name(), "formal_parameter" | "spread_parameter"))
        {
            let mut type_name = java_receiver_type_name(p.child_by_field_name("type"), source);
            let names = match p.child_by_field_name("name") {
                Some(n) => vec![read_text(n, source)],
                // `Svc... svc` names itself in a declarator: an array, none
                // of whose type's methods can be called on it.
                None => {
                    type_name = None;
                    java_declarator_names(p, source)
                }
            };
            for name in names {
                if type_name.is_none() {
                    // `String svc`, `int svc`, `T svc`: no project type, but
                    // it still hides the field, whose type must not stand in
                    // (Graphify 0.9.129, #5925).
                    ambiguous.insert(name);
                } else {
                    bind(&mut types, &mut ambiguous, name, type_name.clone());
                }
            }
        }
    }
    let mut stack = match body {
        None => vec![],
        Some(body) if JAVA_CALLABLE_DECLARATIONS.contains(&node.kind_name()) => children(body),
        // An initializer: the value itself may be a lambda.
        Some(body) => vec![body],
    };
    while let Some(n) = stack.pop() {
        if matches!(
            n.kind_name(),
            "class_declaration"
                | "class_body"
                | "interface_declaration"
                | "record_declaration"
                | "enum_declaration"
                | "annotation_type_declaration"
        ) {
            continue;
        }
        if n.kind_name() == "lambda_expression" {
            for (name, type_name) in java_lambda_parameters(n, source) {
                if type_name.is_none()
                    || fields
                        .get(&name)
                        .is_some_and(|t| Some(t) != type_name.as_ref())
                {
                    types.remove(&name);
                    ambiguous.insert(name);
                } else {
                    bind(&mut types, &mut ambiguous, name, type_name);
                }
            }
        }
        if n.kind_name() == "local_variable_declaration" {
            let type_name = java_receiver_type_name(n.child_by_field_name("type"), source);
            for name in java_declarator_names(n, source) {
                if fields
                    .get(&name)
                    .is_some_and(|t| Some(t) != type_name.as_ref())
                {
                    types.remove(&name);
                    ambiguous.insert(name);
                } else {
                    bind(&mut types, &mut ambiguous, name, type_name.clone());
                }
            }
        }
        stack.extend(children(n));
    }
    let mut out = fields.clone();
    out.extend(types);
    out.retain(|name, _| !ambiguous.contains(name));
    out.extend(
        fields
            .iter()
            .map(|(name, t)| (format!("this.{name}"), t.clone())),
    );
    out
}
/// `_java_lombok_getter_annotation`: the `@Getter` annotation on a
/// declaration when it is Lombok's (`@lombok.Getter`, or a bare `@Getter`
/// in a file importing `lombok.Getter` or `lombok.*`); `None` for
/// `@Getter(AccessLevel.NONE)`.
fn java_lombok_getter_annotation<'t>(declaration: Node<'t>, source: &[u8]) -> Option<Node<'t>> {
    static IMPORT: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
        regex::bytes::Regex::new(r"(?m)^\s*import\s+lombok\s*\.\s*(?:Getter|\*)\s*;").unwrap()
    });
    static NONE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\bNONE\b").unwrap());
    for anno in java_annotation_nodes(declaration) {
        let raw = anno
            .child_by_field_name("name")
            .map(|n| read_text(n, source))
            .unwrap_or_default();
        if raw == "Getter" && !IMPORT.is_match(source) {
            continue;
        }
        if raw != "Getter" && raw != "lombok.Getter" {
            continue;
        }
        if anno
            .child_by_field_name("arguments")
            .is_some_and(|a| NONE.is_match(&read_text(a, source)))
        {
            return None;
        }
        return Some(anno);
    }
    None
}
/// `_java_lombok_getters` (Graphify 0.9.114, #5148): the getters Lombok
/// `@Getter` writes for a field: `get` + the capitalised name, or `is` for
/// a primitive `boolean` (`boolean isX` keeps its name). A field annotation
/// covers static and instance fields, a class annotation instance fields
/// only; a declared zero-argument method of that name (any case) wins.
pub fn java_lombok_getters(field: Node<'_>, source: &[u8]) -> Vec<String> {
    let Some(body) = field.parent() else {
        return vec![];
    };
    let Some(owner) = body.parent() else {
        return vec![];
    };
    if java_lombok_getter_annotation(field, source).is_none() {
        let named_getter = java_annotation_nodes(field).into_iter().any(|a| {
            a.child_by_field_name("name").is_some_and(|n| {
                matches!(read_text(n, source).as_str(), "Getter" | "lombok.Getter")
            })
        });
        let is_static = children(field).into_iter().any(|c| {
            c.kind_name() == "modifiers" && children(c).iter().any(|m| m.kind_name() == "static")
        });
        if named_getter || is_static || java_lombok_getter_annotation(owner, source).is_none() {
            return vec![];
        }
    }
    let is_boolean = field
        .child_by_field_name("type")
        .is_some_and(|t| read_text(t, source) == "boolean");
    let declared = children(body)
        .into_iter()
        .filter(|c| c.kind_name() == "method_declaration")
        .filter(|c| {
            c.child_by_field_name("parameters").is_some_and(|p| {
                !children(p)
                    .iter()
                    .any(|x| matches!(x.kind_name(), "formal_parameter" | "spread_parameter"))
            })
        })
        .filter_map(|c| c.child_by_field_name("name"))
        .map(|n| read_text(n, source).to_lowercase())
        .collect::<BTreeSet<_>>();
    let mut names = vec![];
    for name in java_declarator_names(field, source) {
        let getter = if is_boolean
            && name.starts_with("is")
            && name[2..].chars().next().is_some_and(char::is_uppercase)
        {
            name
        } else {
            let mut chars = name.chars();
            let first = chars
                .next()
                .map(|c| c.to_uppercase().collect::<String>())
                .unwrap_or_default();
            format!(
                "{}{first}{}",
                if is_boolean { "is" } else { "get" },
                chars.as_str()
            )
        };
        if !declared.contains(&getter.to_lowercase()) {
            names.push(getter);
        }
    }
    names
}
pub fn java_annotation_nodes(node: Node<'_>) -> Vec<Node<'_>> {
    first_child(node, &["modifiers"])
        .map(|m| {
            children(m)
                .into_iter()
                .filter(|c| matches!(c.kind_name(), "marker_annotation" | "annotation"))
                .collect()
        })
        .unwrap_or_default()
}
pub fn java_annotation_names(node: Node<'_>, source: &[u8]) -> Vec<(String, String)> {
    java_annotation_nodes(node)
        .into_iter()
        .filter_map(|a| {
            a.child_by_field_name("name")
                .or_else(|| first_child(a, &["identifier", "scoped_identifier", "type_identifier"]))
        })
        .filter_map(|n| {
            let raw = read_text(n, source);
            let text = raw.rsplit('.').next().unwrap_or("").to_owned();
            (!text.is_empty()).then_some((text, raw))
        })
        .collect()
}
pub fn java_annotation_class_literal_refs(node: Node<'_>, source: &[u8]) -> Vec<String> {
    let mut names = vec![];
    for a in java_annotation_nodes(node) {
        if let Some(args) = a.child_by_field_name("arguments") {
            let mut stack = vec![args];
            while let Some(n) = stack.pop() {
                if n.kind_name() == "class_literal" {
                    let mut refs = vec![];
                    java_collect_type_refs(
                        named(n).first().copied(),
                        source,
                        false,
                        &mut refs,
                        None,
                        true,
                    );
                    names.extend(refs.into_iter().map(|(name, _)| name));
                    continue;
                }
                stack.extend(named(n));
            }
        }
    }
    names
}
pub fn php_name_text(node: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    let name = read_text(node?, source)
        .rsplit('\\')
        .next()
        .unwrap_or("")
        .to_owned();
    (!name.is_empty()).then_some(name)
}
/// `_php_declared_type_name` (0.9.89): the single class a PHP type
/// annotation names (`Greeter`, `?Greeter`); a union, an intersection or a
/// primitive names no one class.
pub fn php_declared_type_name(node: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    let mut n = node?;
    if n.kind_name() == "optional_type" {
        n = named(n).into_iter().next()?;
    }
    if n.kind_name() != "named_type" {
        return None;
    }
    php_name_text(first_child(n, &["name", "qualified_name"]), source)
}
/// `_php_variable_text`: the bare name a `variable_name` binds (`$g` -> `g`).
pub fn php_variable_text(node: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    let n = node.filter(|n| n.kind_name() == "variable_name")?;
    first_child(n, &["name"]).map(|c| read_text(c, source))
}
/// `_php_first_declared_type`: the first single-class annotation among the
/// node's direct children.
fn php_first_declared_type(node: Node<'_>, source: &[u8]) -> Option<String> {
    children(node)
        .into_iter()
        .find_map(|c| php_declared_type_name(Some(c), source).filter(|t| !t.is_empty()))
}
/// `_PHP_CALLABLE_TYPES` (Graphify 0.9.132, #6125): the PHP variable
/// scopes beside the file.
const PHP_CALLABLE_TYPES: [&str; 4] = [
    "function_definition",
    "method_declaration",
    "anonymous_function",
    "arrow_function",
];
/// `_PHP_CLASS_SCOPE_TYPES`: the bodies whose properties `$this->p` reads.
const PHP_CLASS_SCOPE_TYPES: [&str; 5] = [
    "class_declaration",
    "trait_declaration",
    "enum_declaration",
    "interface_declaration",
    "anonymous_class",
];
/// One PHP variable scope: a function, method, closure, arrow fn or the file.
struct PhpScope {
    kind: &'static str,
    parent: Option<usize>,
    vars: BTreeMap<String, Option<String>>,
    params: BTreeSet<String>,
    uses: BTreeSet<String>,
    ref_uses: BTreeSet<String>,
}
impl PhpScope {
    fn new(kind: &'static str, parent: Option<usize>) -> Self {
        Self {
            kind,
            parent,
            vars: BTreeMap::new(),
            params: BTreeSet::new(),
            uses: BTreeSet::new(),
            ref_uses: BTreeSet::new(),
        }
    }
}
/// A class's property types: declared ones, else what its own methods
/// assign to an untyped `private` one.
struct PhpClassProps {
    declared: BTreeMap<String, Option<String>>,
    untyped: BTreeSet<String>,
    /// (property, `new` class, variable name, scope of the write).
    assigned: Vec<(String, Option<String>, Option<String>, usize)>,
    /// A trait, or a class using one: trait code writes properties unseen.
    closed: bool,
}
/// `_php_bind`: two different bindings of one name make it untyped.
fn php_bind(table: &mut BTreeMap<String, Option<String>>, name: Option<&str>, ty: Option<String>) {
    let Some(name) = name.filter(|n| !n.is_empty() && *n != "this") else {
        return;
    };
    match table.get_mut(name) {
        Some(old) if *old != ty => *old = None,
        Some(_) => {}
        None => {
            table.insert(name.to_string(), ty);
        }
    }
}
/// `_php_new_class_name`: `Foo` for `new Foo(...)`; `None` for `new self`,
/// `new $cls`, `new class {}`.
fn php_new_class_name(node: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    let node = node.filter(|n| n.kind_name() == "object_creation_expression")?;
    for c in children(node) {
        match c.kind_name() {
            "name" | "qualified_name" => {
                let text = php_name_text(Some(c), source)?;
                return (!matches!(text.to_lowercase().as_str(), "self" | "static" | "parent"))
                    .then_some(text);
            }
            "anonymous_class" => return None,
            _ => {}
        }
    }
    None
}
/// `_php_property_name`: `(p, the object is $this)` for `$x->p` / `$x?->p`;
/// `None` for anything else (`$x->{$p}`).
fn php_property_name(node: Option<Node<'_>>, source: &[u8]) -> Option<(String, bool)> {
    let node = node.filter(|n| {
        matches!(
            n.kind_name(),
            "member_access_expression" | "nullsafe_member_access_expression"
        )
    })?;
    let field = node
        .child_by_field_name("name")
        .filter(|f| f.kind_name() == "name")?;
    let inner = node.child_by_field_name("object");
    Some((
        read_text(field, source),
        php_variable_text(inner, source).as_deref() == Some("this"),
    ))
}
/// `_php_receiver_types_at_calls` (Graphify 0.9.132, #6125): call start
/// byte -> (receiver name, declared type), scoped like PHP. A `$var`
/// receiver is typed only by its own function's bindings (parameters, `$v =
/// new T()`); an arrow fn also sees its parent's variables, a closure those
/// its `use` clause lists, and a write inside either still counts against
/// the imported type (a `use (&$v)` write in the parent too). A `$this->p`
/// receiver is typed by its class's property declaration or promoted
/// constructor parameter; an untyped `private` property by what the class
/// body assigns to it, unless the class is or uses a trait, or the file
/// writes the property any other way or any property by a computed name.
/// A name bound to two types, or to anything but `new T()`, is untyped.
/// Flow-insensitive: one answer for every call in the scope.
pub fn php_receiver_types_at_calls(
    root: Node<'_>,
    source: &[u8],
) -> BTreeMap<usize, (String, Option<String>)> {
    let var = |n: Option<Node<'_>>| php_variable_text(n, source).filter(|t| !t.is_empty());
    let mut scopes = vec![PhpScope::new("file", None)];
    let mut classes: Vec<PhpClassProps> = vec![];
    // (call start, is a `$this->p` receiver, name, scope, class).
    let mut pending: Vec<(usize, bool, String, usize, Option<usize>)> = vec![];
    let mut closures: Vec<usize> = vec![];
    // Property names the file writes other than by `$this->p = ...` in a
    // class body, and whether it writes one by a computed name.
    let mut foreign_writes: BTreeSet<String> = BTreeSet::new();
    let mut dynamic_write = false;
    // Everything a destructuring or foreach target writes is untyped.
    fn untype_targets(
        node: Node<'_>,
        scope: &mut PhpScope,
        foreign: &mut BTreeSet<String>,
        source: &[u8],
    ) {
        let mut walk = vec![node];
        while let Some(w) = walk.pop() {
            if w.kind_name() == "variable_name" {
                php_bind(
                    &mut scope.vars,
                    php_variable_text(Some(w), source).as_deref(),
                    None,
                );
                continue;
            }
            if let Some((p, _)) = php_property_name(Some(w), source) {
                foreign.insert(p);
            }
            walk.extend(named(w));
        }
    }
    let mut stack: Vec<(Node<'_>, usize, Option<usize>)> = vec![(root, 0, None)];
    while let Some((n, mut scope, props)) = stack.pop() {
        let t = n.kind_name();
        if PHP_CLASS_SCOPE_TYPES.contains(&t) {
            let uses_trait = named(n)
                .into_iter()
                .find(|c| c.kind_name() == "declaration_list")
                .is_some_and(|body| {
                    named(body)
                        .iter()
                        .any(|c| c.kind_name() == "use_declaration")
                });
            let outer = props;
            classes.push(PhpClassProps {
                declared: BTreeMap::new(),
                untyped: BTreeSet::new(),
                assigned: vec![],
                closed: t == "trait_declaration" || uses_trait,
            });
            let own = Some(classes.len() - 1);
            // `new class($this->p)`: the arguments run in the enclosing method.
            for c in named(n).into_iter().rev() {
                let p = if c.kind_name() == "arguments" {
                    outer
                } else {
                    own
                };
                stack.push((c, scope, p));
            }
            continue;
        }
        if PHP_CALLABLE_TYPES.contains(&t) {
            let kind = match t {
                "arrow_function" => "arrow",
                "anonymous_function" => "closure",
                _ => "function",
            };
            // A named function or method sees nothing of the code around it.
            scopes.push(PhpScope::new(kind, (kind != "function").then_some(scope)));
            scope = scopes.len() - 1;
            if kind == "closure" {
                closures.push(scope);
            }
            for c in children(n) {
                match c.kind_name() {
                    "formal_parameters" => {
                        for param in children(c) {
                            let Some(name) = var(first_child(param, &["variable_name"])) else {
                                continue;
                            };
                            // A variadic `Foo ...$xs` is an array: never typed.
                            scopes[scope].params.insert(name.clone());
                            if matches!(
                                param.kind_name(),
                                "simple_parameter" | "property_promotion_parameter"
                            ) {
                                let ty = php_first_declared_type(param, source);
                                php_bind(&mut scopes[scope].vars, Some(&name), ty.clone());
                                if param.kind_name() == "property_promotion_parameter"
                                    && let Some(p) = props
                                {
                                    php_bind(&mut classes[p].declared, Some(&name), ty);
                                }
                            }
                        }
                    }
                    "anonymous_function_use_clause" => {
                        for v in children(c) {
                            let target = if v.kind_name() == "variable_name" {
                                Some(v)
                            } else {
                                first_child(v, &["variable_name"])
                            };
                            if let Some(name) = var(target) {
                                scopes[scope].uses.insert(name.clone());
                                if v.kind_name() == "by_ref" {
                                    scopes[scope].ref_uses.insert(name);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        } else if t == "property_declaration"
            && let Some(p) = props
        {
            let ty = php_first_declared_type(n, source);
            let kids = children(n);
            let visibility = kids
                .iter()
                .rev()
                .find(|c| c.kind_name() == "visibility_modifier")
                .map(|c| read_text(*c, source))
                .unwrap_or_else(|| "public".to_string());
            let is_static = kids.iter().any(|c| c.kind_name() == "static_modifier");
            for element in kids.iter().filter(|c| c.kind_name() == "property_element") {
                let name = var(first_child(*element, &["variable_name"]));
                if ty.is_some() {
                    php_bind(&mut classes[p].declared, name.as_deref(), ty.clone());
                } else if let Some(name) = name
                    && visibility == "private"
                    && !is_static
                {
                    classes[p].untyped.insert(name);
                }
            }
        } else if matches!(
            t,
            "assignment_expression"
                | "augmented_assignment_expression"
                | "reference_assignment_expression"
        ) {
            let plain = t == "assignment_expression";
            let left = n.child_by_field_name("left");
            let right = plain.then(|| n.child_by_field_name("right")).flatten();
            if let Some(left) = left {
                if left.kind_name() == "variable_name" {
                    let ty = if plain {
                        php_new_class_name(right, source)
                    } else {
                        None
                    };
                    php_bind(&mut scopes[scope].vars, var(Some(left)).as_deref(), ty);
                } else if matches!(
                    left.kind_name(),
                    "list_literal" | "array_creation_expression"
                ) {
                    untype_targets(left, &mut scopes[scope], &mut foreign_writes, source);
                } else {
                    match php_property_name(Some(left), source) {
                        None => {
                            if matches!(
                                left.kind_name(),
                                "member_access_expression" | "nullsafe_member_access_expression"
                            ) {
                                dynamic_write = true;
                            }
                        }
                        Some((prop, on_this)) => match props.filter(|_| on_this && plain) {
                            Some(p) => classes[p].assigned.push((
                                prop,
                                php_new_class_name(right, source),
                                right
                                    .filter(|r| r.kind_name() == "variable_name")
                                    .and_then(|r| var(Some(r))),
                                scope,
                            )),
                            None => {
                                foreign_writes.insert(prop);
                            }
                        },
                    }
                }
            }
            if t == "reference_assignment_expression"
                && let Some(r) = n.child_by_field_name("right")
            {
                // `$r = &$this->p`: every later write to `$r` writes `p`.
                untype_targets(r, &mut scopes[scope], &mut foreign_writes, source);
            }
        } else if matches!(t, "by_ref" | "argument") {
            // `&$this->p`, and `fill($this->p)`: the callee may take it by
            // reference, its signature usually in another file.
            for mut c in named(n) {
                while c.kind_name() == "parenthesized_expression"
                    && let Some(first) = named(c).into_iter().next()
                {
                    c = first;
                }
                if let Some((p, _)) = php_property_name(Some(c), source) {
                    foreign_writes.insert(p);
                }
            }
        } else if t == "foreach_statement" {
            let mut after_as = false;
            for c in children(n) {
                match c.kind_name() {
                    "as" => after_as = true,
                    ")" => break,
                    _ if after_as && c.is_named() => {
                        untype_targets(c, &mut scopes[scope], &mut foreign_writes, source)
                    }
                    _ => {}
                }
            }
        } else if matches!(
            t,
            "catch_clause" | "global_declaration" | "static_variable_declaration"
        ) {
            for c in children(n)
                .into_iter()
                .filter(|c| c.kind_name() == "variable_name")
            {
                php_bind(&mut scopes[scope].vars, var(Some(c)).as_deref(), None);
            }
        } else if matches!(
            t,
            "member_call_expression" | "nullsafe_member_call_expression"
        ) {
            let obj = n.child_by_field_name("object");
            let start = n.start_byte();
            if obj.is_some_and(|o| o.kind_name() == "variable_name") {
                if let Some(name) = var(obj).filter(|name| name != "this") {
                    pending.push((start, false, name, scope, props));
                }
            } else if let Some((p, true)) = php_property_name(obj, source) {
                pending.push((start, true, p, scope, props));
            }
        }
        for c in named(n).into_iter().rev() {
            stack.push((c, scope, props));
        }
    }
    // A `use (&$v)` closure writes the parent's `$v`: innermost first, so a
    // write two closures deep reaches every scope sharing the variable.
    for &closure in closures.iter().rev() {
        let updates = scopes[closure]
            .ref_uses
            .iter()
            .filter_map(|name| {
                scopes[closure]
                    .vars
                    .get(name)
                    .map(|ty| (name.clone(), ty.clone()))
            })
            .collect::<Vec<_>>();
        if let Some(parent) = scopes[closure].parent {
            for (name, ty) in updates {
                php_bind(&mut scopes[parent].vars, Some(&name), ty);
            }
        }
    }
    fn var_type(scopes: &[PhpScope], scope: Option<usize>, name: &str) -> Option<String> {
        let s = &scopes[scope?];
        let inherits = !s.params.contains(name)
            && (s.kind == "arrow" || (s.kind == "closure" && s.uses.contains(name)));
        if !inherits {
            return s.vars.get(name).cloned().flatten();
        }
        let outer = var_type(scopes, s.parent, name);
        match s.vars.get(name) {
            None => outer,
            Some(own) if *own == outer => outer,
            Some(_) => None,
        }
    }
    let mut prop_tables: BTreeMap<usize, BTreeMap<String, Option<String>>> = BTreeMap::new();
    let mut out = BTreeMap::new();
    for (start, is_prop, name, scope, props) in pending {
        let ty = if !is_prop {
            var_type(&scopes, Some(scope), &name)
        } else if let Some(p) = props {
            let class = &classes[p];
            if let Some(declared) = class.declared.get(&name) {
                declared.clone()
            } else if class.closed
                || !class.untyped.contains(&name)
                || foreign_writes.contains(&name)
                || dynamic_write
            {
                None
            } else {
                let table = prop_tables.entry(p).or_insert_with(|| {
                    let mut table = BTreeMap::new();
                    for (prop, new_class, variable, at) in &class.assigned {
                        let ty = new_class.clone().or_else(|| {
                            variable
                                .as_deref()
                                .and_then(|v| var_type(&scopes, Some(*at), v))
                        });
                        php_bind(&mut table, Some(prop), ty);
                    }
                    table
                });
                table.get(&name).cloned().flatten()
            }
        } else {
            None
        };
        out.insert(start, (name, ty));
    }
    out
}
pub fn php_collect_type_refs(
    node: Option<Node<'_>>,
    source: &[u8],
    generic: bool,
    out: &mut TypeRefs,
) {
    let Some(n) = node else { return };
    match n.kind_name() {
        "primitive_type" => {}
        "named_type" => {
            if let Some(name) = php_name_text(first_child(n, &["name", "qualified_name"]), source) {
                push(out, name, generic)
            }
        }
        "name" | "qualified_name" => {
            if let Some(name) = php_name_text(Some(n), source) {
                push(out, name, generic)
            }
        }
        _ => {
            if n.is_named() {
                for c in named(n) {
                    php_collect_type_refs(Some(c), source, generic, out)
                }
            }
        }
    }
}
pub fn php_method_return_type_node(node: Node<'_>) -> Option<Node<'_>> {
    let mut saw = false;
    for c in children(node) {
        if c.kind_name() == "formal_parameters" {
            saw = true;
            continue;
        }
        if saw
            && c.is_named()
            && matches!(
                c.kind_name(),
                "named_type"
                    | "primitive_type"
                    | "nullable_type"
                    | "union_type"
                    | "intersection_type"
                    | "optional_type"
            )
        {
            return Some(c);
        }
    }
    None
}
pub fn kotlin_user_type_name(node: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    let mut name = None;
    for c in children(node?) {
        let n = if matches!(c.kind_name(), "identifier" | "type_identifier") {
            Some(c)
        } else if c.kind_name() == "simple_user_type" {
            first_child(c, &["identifier", "type_identifier"])
        } else {
            None
        };
        if let Some(n) = n {
            let text = read_text(n, source);
            if !text.is_empty() {
                name = Some(text);
            }
        }
    }
    name
}
const PHP_ROUTING_VERBS: [&str; 9] = [
    "any", "delete", "get", "map", "match", "options", "patch", "post", "put",
];
/// `VERB /path` for a PHP closure passed to a routing call, with the string
/// prefixes of enclosing route groups and fluent chains (`_php_get_route_name`,
/// #3409). A closure nested in a non-route closure gets no route name.
///
/// Only string arguments before the closure's own argument count (Graphify
/// 0.9.107, #5135; earlier upstream compared nodes by object identity, which
/// never matched, so a string after the closure named the route).
pub fn php_route_name(closure: Node<'_>, source: &[u8]) -> Option<String> {
    let string = |n: Node<'_>| matches!(n.kind_name(), "string" | "encapsed_string");
    let unquote = |n: Node<'_>| read_text(n, source).trim_matches(['\'', '"']).to_string();
    let rooted = |p: String| {
        if p.starts_with('/') {
            p
        } else {
            format!("/{p}")
        }
    };
    let mut prefixes = vec![];
    let mut verb: Option<String> = None;
    let mut current = closure.parent();
    while let Some(node) = current {
        if matches!(
            node.kind_name(),
            "function_definition" | "method_declaration" | "class_declaration"
        ) {
            break;
        }
        if node.kind_name() == "argument"
            && let Some(arguments) = node.parent().filter(|a| a.kind_name() == "arguments")
            && let Some(call) = arguments.parent().filter(|c| {
                matches!(
                    c.kind_name(),
                    "member_call_expression"
                        | "function_call_expression"
                        | "scoped_call_expression"
                )
            })
        {
            let method = call
                .child_by_field_name("name")
                .or_else(|| call.child_by_field_name("function"))
                .map(|n| read_text(n, source).to_lowercase())
                .unwrap_or_default();
            let path = children(arguments)
                .into_iter()
                .take_while(|sibling| *sibling != node)
                .find_map(|sibling| {
                    let target = if sibling.kind_name() == "argument" {
                        children(sibling)
                            .into_iter()
                            .find(|c| string(*c))
                            .unwrap_or(sibling)
                    } else {
                        sibling
                    };
                    string(target).then(|| unquote(target))
                });
            if verb.is_none() {
                match path {
                    Some(p)
                        if p.starts_with('/') && PHP_ROUTING_VERBS.contains(&method.as_str()) =>
                    {
                        verb = Some(method.to_uppercase());
                        prefixes.push(p);
                    }
                    _ => return None,
                }
            } else if let Some(p) = path.filter(|p| !p.is_empty()) {
                prefixes.push(rooted(p));
            }
            let mut fluent = call.child_by_field_name("object");
            while let Some(link) = fluent.filter(|f| f.kind_name() == "member_call_expression") {
                if let Some(args) = link.child_by_field_name("arguments") {
                    for arg in children(args)
                        .into_iter()
                        .filter(|c| c.kind_name() == "argument")
                    {
                        if let Some(s) = children(arg).into_iter().find(|c| string(*c)) {
                            let p = unquote(s);
                            if !p.is_empty() {
                                prefixes.push(rooted(p));
                            }
                        }
                    }
                }
                fluent = link.child_by_field_name("object");
            }
            current = call.parent();
            continue;
        }
        if matches!(node.kind_name(), "anonymous_function" | "arrow_function") && verb.is_none() {
            return None;
        }
        current = node.parent();
    }
    let verb = verb?;
    let segments = prefixes
        .iter()
        .rev()
        .map(|p| p.trim_matches('/'))
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>();
    Some(format!("{verb} /{}", segments.join("/")))
}
/// Simple names of the annotations in a Kotlin declaration's `modifiers`
/// (`_kotlin_annotation_names`): `@Inject`, `@field:Inject`, `@Named("x")`
/// and bracketed lists such as `@[Inject VisibleForTesting]`.
pub fn kotlin_annotation_names(declaration: Node<'_>, source: &[u8]) -> Vec<String> {
    let Some(modifiers) = first_child(declaration, &["modifiers"]) else {
        return vec![];
    };
    let mut names = vec![];
    for annotation in children(modifiers)
        .into_iter()
        .filter(|c| c.kind_name() == "annotation")
    {
        for sub in children(annotation) {
            let user_type = match sub.kind_name() {
                "user_type" => Some(sub),
                "constructor_invocation" => first_child(sub, &["user_type"]),
                _ => None,
            };
            if let Some(name) = kotlin_user_type_name(user_type, source).filter(|n| !n.is_empty()) {
                names.push(name);
            }
        }
    }
    names
}
/// Type names used as class literals in a Kotlin declaration's annotation
/// arguments (`_kotlin_annotation_class_literal_refs`, 0.9.74 #3835):
/// `@ManyToOne(targetEntity = Customer::class)` yields `Customer`.
pub fn kotlin_annotation_class_literal_refs(declaration: Node<'_>, source: &[u8]) -> Vec<String> {
    let Some(modifiers) = first_child(declaration, &["modifiers"]) else {
        return vec![];
    };
    let mut names = vec![];
    let mut seen = BTreeSet::new();
    for annotation in children(modifiers)
        .into_iter()
        .filter(|c| c.kind_name() == "annotation")
    {
        for invocation in children(annotation)
            .into_iter()
            .filter(|c| c.kind_name() == "constructor_invocation")
        {
            let Some(args) = first_child(invocation, &["value_arguments"]) else {
                continue;
            };
            let mut stack = vec![args];
            while let Some(current) = stack.pop() {
                if current.kind_name() == "navigation_expression" {
                    let (mut double_colon, mut rhs_is_class, mut lhs) = (false, false, None);
                    for ch in children(current) {
                        let text = read_text(ch, source);
                        if ch.kind_name() == "::" || text == "::" {
                            double_colon = true;
                        } else if double_colon
                            && matches!(ch.kind_name(), "identifier" | "simple_identifier")
                            && text == "class"
                        {
                            rhs_is_class = true;
                        } else if !double_colon && ch.is_named() {
                            lhs = Some(ch);
                        }
                    }
                    if let Some(lhs) = lhs.filter(|_| double_colon && rhs_is_class) {
                        let raw = read_text(lhs, source);
                        let text = raw.rsplit('.').next().unwrap_or("").to_owned();
                        if !text.is_empty()
                            && !set("_KOTLIN_BUILTIN_TYPES").contains(&text)
                            && !set("_JAVA_BUILTIN_TYPES").contains(&text)
                            && seen.insert(text.clone())
                        {
                            names.push(text);
                        }
                        continue;
                    }
                }
                stack.extend(named(current));
            }
        }
    }
    names
}
fn kotlin_push(
    n: Node<'_>,
    source: &[u8],
    generic: bool,
    out: &mut TypeRefs,
    skip: &BTreeSet<String>,
) {
    let text = read_text(n, source);
    if !set("_KOTLIN_BUILTIN_TYPES").contains(&text)
        && !set("_JAVA_BUILTIN_TYPES").contains(&text)
        && !skip.contains(&text)
    {
        push(out, text, generic)
    }
}
/// The names of the `type_parameter`s of every `type_parameters` list on
/// `node` and its ancestors, each the first child of one of `kinds`. The
/// generic type parameters in scope are local bindings, not corpus symbols:
/// a reference to one would mint a sourceless stub every `<T>` shares
/// (Graphify 0.9.89).
fn type_parameters_in_scope(
    node: Node<'_>,
    source: &[u8],
    list: &str,
    params: &[&str],
    kinds: &[&str],
) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut scope = Some(node);
    while let Some(n) = scope {
        for child in children(n).into_iter().filter(|c| c.kind_name() == list) {
            for param in children(child)
                .into_iter()
                .filter(|p| params.contains(&p.kind_name()))
            {
                if let Some(sub) = children(param)
                    .into_iter()
                    .find(|c| kinds.contains(&c.kind_name()))
                {
                    let name = read_text(sub, source);
                    if !name.is_empty() {
                        names.insert(name);
                    }
                }
            }
        }
        scope = n.parent();
    }
    names
}
/// `_kotlin_type_parameters_in_scope` (0.9.89): `class Box<T>` / `fun <R>`.
pub fn kotlin_type_parameters_in_scope(node: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    type_parameters_in_scope(
        node,
        source,
        "type_parameters",
        &["type_parameter"],
        &["identifier", "type_identifier"],
    )
}
pub fn kotlin_collect_type_refs(
    node: Option<Node<'_>>,
    source: &[u8],
    generic: bool,
    out: &mut TypeRefs,
) {
    let Some(n) = node else { return };
    let skip = kotlin_type_parameters_in_scope(n, source);
    kotlin_collect_type_refs_in(n, source, generic, out, &skip)
}
fn kotlin_collect_type_refs_in(
    n: Node<'_>,
    source: &[u8],
    generic: bool,
    out: &mut TypeRefs,
    skip: &BTreeSet<String>,
) {
    match n.kind_name() {
        "integral_literal" | "boolean_literal" => {}
        "identifier" | "type_identifier" => kotlin_push(n, source, generic, out, skip),
        "user_type" => {
            for c in children(n) {
                if matches!(c.kind_name(), "identifier" | "type_identifier") {
                    kotlin_push(c, source, generic, out, skip);
                    break;
                }
                if c.kind_name() == "simple_user_type" {
                    if let Some(s) = first_child(c, &["identifier", "type_identifier"]) {
                        kotlin_push(s, source, generic, out, skip)
                    }
                    break;
                }
            }
            for args in children(n)
                .into_iter()
                .filter(|c| c.kind_name() == "type_arguments")
            {
                for arg in children(args) {
                    if arg.kind_name() == "type_projection" {
                        for sub in named(arg) {
                            kotlin_collect_type_refs_in(sub, source, true, out, skip)
                        }
                    } else if arg.is_named() {
                        kotlin_collect_type_refs_in(arg, source, true, out, skip)
                    }
                }
            }
        }
        _ => {
            if n.is_named() {
                for c in named(n) {
                    kotlin_collect_type_refs_in(c, source, generic, out, skip)
                }
            }
        }
    }
}
pub fn kotlin_property_type_node(node: Node<'_>) -> Option<Node<'_>> {
    for c in children(node) {
        if c.kind_name() == "variable_declaration"
            && let Some(n) = first_child(c, &["user_type", "nullable_type", "type_reference"])
        {
            return Some(n);
        }
        if matches!(
            c.kind_name(),
            "user_type" | "nullable_type" | "type_reference"
        ) {
            return Some(c);
        }
    }
    None
}
pub fn kotlin_function_return_type_node(node: Node<'_>) -> Option<Node<'_>> {
    let mut params = false;
    let mut colon = false;
    for c in children(node) {
        if c.kind_name() == "function_value_parameters" {
            params = true;
            continue;
        }
        if params && c.kind_name() == ":" {
            colon = true;
            continue;
        }
        if colon && c.is_named() {
            return Some(c);
        }
    }
    None
}
pub fn swift_declaration_keyword(node: Node<'_>) -> Option<&str> {
    children(node)
        .into_iter()
        .find(|n| {
            !n.is_named()
                && matches!(
                    n.kind_name(),
                    "class" | "struct" | "enum" | "extension" | "actor"
                )
        })
        .map(|n| n.kind_name())
}
/// `_python_alias_name` (Graphify 0.9.95, #4578): the type name a module-level
/// statement declares as an explicit alias: `type Vector = ...` (PEP 695),
/// `Matrix: TypeAlias = ...` or `UserId = NewType("UserId", int)`. A bare
/// `X = Union[...]` is an alias by convention only. A same-name re-export
/// (`Field: TypeAlias = core.Field`) denotes the original type and declares
/// none; `NewType` always mints a new type, even under its own name.
pub fn python_alias_name(stmt: Node<'_>, source: &[u8]) -> Option<String> {
    let strip = |s: &str| -> String {
        s.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
            .to_owned()
    };
    let before_bracket =
        |node: Node<'_>| strip(read_text(node, source).split('[').next().unwrap_or(""));
    let (name, right) = match stmt.kind_name() {
        "type_alias_statement" => (
            stmt.child_by_field_name("left")
                .map(before_bracket)
                .unwrap_or_default(),
            stmt.child_by_field_name("right"),
        ),
        "expression_statement" if named(stmt).len() == 1 => {
            let assign = named(stmt)[0];
            let left = (assign.kind_name() == "assignment")
                .then(|| assign.child_by_field_name("left"))
                .flatten()
                .filter(|left| left.kind_name() == "identifier")?;
            let name = read_text(left, source);
            let right = assign.child_by_field_name("right");
            match assign.child_by_field_name("type") {
                None => {
                    let callee = right
                        .filter(|r| r.kind_name() == "call")
                        .and_then(|r| r.child_by_field_name("function"));
                    return callee
                        .is_some_and(|c| {
                            ["NewType", "typing.NewType", "typing_extensions.NewType"]
                                .contains(&read_text(c, source).as_str())
                        })
                        .then_some(name);
                }
                Some(annotation) => {
                    if ![
                        "TypeAlias",
                        "typing.TypeAlias",
                        "typing_extensions.TypeAlias",
                    ]
                    .contains(&strip(&read_text(annotation, source)).as_str())
                    {
                        return None;
                    }
                }
            }
            (name, right)
        }
        _ => return None,
    };
    // `str.isidentifier()`.
    let mut chars = name.chars();
    if !chars.next().is_some_and(|c| c == '_' || c.is_alphabetic())
        || !chars.all(|c| c == '_' || c.is_alphanumeric())
    {
        return None;
    }
    let target = right.map(before_bracket).unwrap_or_default();
    if target.rsplit('.').next().unwrap_or("") == name {
        return None;
    }
    Some(name)
}
/// `_python_pre_scan_underscore_collisions`: names that collapse to one node id
/// in a Python module. Module-level functions, classes and explicit type
/// aliases share the module scope (`class Session` / `def session()`, `Foo` /
/// `FOO`, 0.9.92, #2810); a class's direct methods are keyed under the class's
/// own (possibly salted) id. Decorated definitions count as the definition
/// they wrap.
pub fn python_pre_scan_underscore_collisions(
    root: Node<'_>,
    source: &[u8],
    stem: &str,
) -> BTreeMap<String, BTreeSet<String>> {
    fn undecorated(node: Node<'_>) -> Node<'_> {
        if node.kind_name() == "decorated_definition" {
            node.child_by_field_name("definition").unwrap_or(node)
        } else {
            node
        }
    }
    let mut groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut classes = vec![];
    for c in children(root).into_iter().map(undecorated) {
        if let Some(alias) = python_alias_name(c, source) {
            groups
                .entry(make_id([stem, &alias]))
                .or_default()
                .insert(alias);
        } else if c.kind_name() == "function_definition" {
            if let Some(n) = c.child_by_field_name("name") {
                let name = read_text(n, source);
                if !name.is_empty() {
                    groups
                        .entry(make_id([stem, &name]))
                        .or_default()
                        .insert(name);
                }
            }
        } else if c.kind_name() == "class_definition"
            && let (Some(n), Some(body)) =
                (c.child_by_field_name("name"), c.child_by_field_name("body"))
        {
            let class = read_text(n, source);
            if class.is_empty() {
                continue;
            }
            groups
                .entry(make_id([stem, &class]))
                .or_default()
                .insert(class.clone());
            classes.push((class, body));
        }
    }
    let mut module_groups = groups.clone();
    module_groups.retain(|_, names| names.len() >= 2);
    for (class, body) in classes {
        let id = python_underscore_salted_nid(&make_id([stem, &class]), &class, &module_groups);
        for member in children(body)
            .into_iter()
            .map(undecorated)
            .filter(|m| m.kind_name() == "function_definition")
        {
            if let Some(n) = member.child_by_field_name("name") {
                let name = read_text(n, source);
                if !name.is_empty() {
                    groups
                        .entry(make_id([id.as_str(), &name]))
                        .or_default()
                        .insert(name);
                }
            }
        }
    }
    groups.retain(|_, names| names.len() >= 2);
    groups
}
pub fn python_underscore_salted_nid(
    plain: &str,
    name: &str,
    groups: &BTreeMap<String, BTreeSet<String>>,
) -> String {
    underscore_salted_nid(plain, name, groups, &['_'])
}
/// `_cpp_is_method_declarator`: a declarator that declares a member function.
pub fn cpp_is_method_declarator(decl: tree_sitter::Node<'_>) -> bool {
    decl.kind() == "function_declarator"
        || (matches!(decl.kind(), "pointer_declarator" | "reference_declarator")
            && (0..decl.child_count())
                .filter_map(|i| decl.child(i as _))
                .any(|c| c.kind() == "function_declarator"))
}
/// `_underscore_salted_nid`: a name with no colliding sibling keeps its plain
/// id; in a collision the one public name keeps it and every other name is
/// salted with a hash of itself. `private` lists the prefixes that make a
/// name non-public (`_`; JS/TS also `$` and `#`, #4475).
pub fn underscore_salted_nid(
    plain: &str,
    name: &str,
    groups: &BTreeMap<String, BTreeSet<String>>,
    private: &[char],
) -> String {
    underscore_salted_nid_with(plain, name, groups, private, &[], None)
}
/// [`underscore_salted_nid`] with private name suffixes (`_=` in Scala,
/// `!`/`?` in Elixir) and a `leaf` that picks the part of a name whose
/// spelling decides it (Lua judges `M._load` by `_load`), Graphify 0.9.113.
pub fn underscore_salted_nid_with(
    plain: &str,
    name: &str,
    groups: &BTreeMap<String, BTreeSet<String>>,
    private: &[char],
    private_suffixes: &[&str],
    leaf: Option<fn(&str) -> &str>,
) -> String {
    use sha1::Digest;
    let Some(names) = groups.get(plain).filter(|names| names.len() >= 2) else {
        return plain.into();
    };
    let public: Vec<_> = names
        .iter()
        .filter(|n| {
            let part = leaf.map_or(n.as_str(), |f| f(n));
            !part.starts_with(private) && !private_suffixes.iter().any(|s| part.ends_with(s))
        })
        .collect();
    if public.len() == 1 && name == public[0] {
        return plain.into();
    }
    let hash = format!("{:x}", sha1::Sha1::digest(name.as_bytes()));
    make_id([plain, &hash[..6]])
}
/// `_lua_field_leaf`: the field part of `M.load`.
pub fn lua_field_leaf(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}
/// `_lua_pre_scan_field_collisions` (Graphify 0.9.113): a Lua file's
/// table-field functions (`function M._load()` / `M.load()`, `Runner:_start`
/// / `Runner:start`) grouped by the id they would get. A bare `_x` / `x` pair
/// is the module-level rule's (#2810).
pub fn lua_pre_scan_field_collisions(
    root: Node<'_>,
    source: &[u8],
    stem: &str,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut names: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if n.kind_name() == "function_declaration"
            && let Some(name) = n.child_by_field_name("name").filter(|x| {
                matches!(
                    x.kind_name(),
                    "dot_index_expression" | "method_index_expression"
                )
            })
        {
            let text = read_text(name, source).replace(':', ".");
            if !crate::ids::normalize_id(lua_field_leaf(&text)).is_empty() {
                names
                    .entry(make_id([stem, text.as_str()]))
                    .or_default()
                    .insert(text);
            }
        }
        stack.extend(children(n));
    }
    names.retain(|_, ns| ns.len() >= 2);
    names
}
/// `_csharp_method_signature` (Graphify 0.9.95, #4584): a C# method's
/// parameter signature (`` `1:this Foo,ref int,params int[] ``), which tells
/// overloads apart, and the argument counts it accepts: `arity`, `min_arity`
/// for optional, `params` and extension parameters, `variadic` for `params`.
pub fn csharp_method_signature(node: Node<'_>, source: &[u8]) -> (String, Value) {
    csharp_signature_of(node, source, None)
}
/// [`csharp_method_signature`] with the parameter list handed over: a primary
/// constructor's list is an unnamed child of its type declaration, and the
/// type's own type parameters are not the constructor's (Graphify 0.9.104,
/// #5054).
pub fn csharp_signature_of(
    node: Node<'_>,
    source: &[u8],
    primary: Option<Node<'_>>,
) -> (String, Value) {
    let squeeze = |n: Node<'_>| read_text(n, source).split_whitespace().collect::<String>();
    let mut parts = vec![];
    let (mut arity, mut required) = (0i64, 0i64);
    let (mut variadic, mut extension) = (false, false);
    let params = primary
        .or_else(|| node.child_by_field_name("parameters"))
        .map(children)
        .unwrap_or_default();
    // The method's own type parameters, so `this T` can be told apart from a
    // method on a real class that happens to be named T (Graphify 0.9.105,
    // #4828).
    let type_param_nodes = children(node)
        .into_iter()
        .filter(|c| c.kind_name() == "type_parameter_list")
        .flat_map(children)
        .filter(|p| matches!(p.kind_name(), "type_parameter" | "identifier"))
        .collect::<Vec<_>>();
    let type_param_names = type_param_nodes
        .iter()
        .map(|p| squeeze(*p))
        .collect::<BTreeSet<_>>();
    let mut extended_type: Option<String> = None;
    let mut extended_arity = 0usize;
    let mut extended_is_type_param = false;
    for (i, c) in params.iter().enumerate() {
        if c.kind_name() == "parameter" {
            let mut words = children(*c)
                .into_iter()
                .filter(|m| m.kind_name() == "modifier")
                .map(|m| read_text(m, source))
                .collect::<Vec<_>>();
            let this = words.iter().any(|m| m == "this");
            words.push(
                c.child_by_field_name("type")
                    .map(squeeze)
                    .unwrap_or_default(),
            );
            parts.push(words.join(" "));
            arity += 1;
            if this && arity == 1 {
                extension = true;
                // The extended type is the join key an extension call site
                // needs: the same simple name a receiver is stamped with.
                let type_node = c.child_by_field_name("type");
                if let Some((name, _, _)) =
                    super::engine_scope::read_csharp_type_name(type_node, source)
                        .filter(|info| !info.0.is_empty())
                {
                    extended_type = Some(name);
                    extended_arity = type_node
                        .map(children)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|ch| ch.kind_name() == "type_argument_list")
                        .flat_map(children)
                        .filter(|a| a.is_named())
                        .count();
                }
                extended_is_type_param = extended_type
                    .as_ref()
                    .is_some_and(|t| type_param_names.contains(t));
            }
            if !children(*c).into_iter().any(|x| x.kind_name() == "=") {
                required += 1;
            }
        } else if c.kind_name() == "params" {
            parts.push(format!(
                "params {}",
                params.get(i + 1).map(|n| squeeze(*n)).unwrap_or_default()
            ));
            arity += 1;
            variadic = true;
        }
    }
    let type_params = if primary.is_some() {
        0
    } else {
        type_param_nodes.len()
    };
    let mut signature = parts.join(",");
    if type_params > 0 {
        signature = format!("`{type_params}:{signature}");
    }
    let mut meta = json!({"arity": arity});
    // An extension method is also called as `x.M(rest)`, one argument short.
    let min_arity = if extension { required - 1 } else { required };
    if min_arity < arity {
        meta["min_arity"] = json!(min_arity);
    }
    if variadic {
        meta["variadic"] = json!(true);
    }
    if extension {
        // Call-side facts: the extension pass indexes declarations by
        // `extended_type` and binds `recv.M(args)` against `[min_arity,
        // arity]` (Graphify 0.9.105, #4828).
        meta["extension"] = json!(true);
        if let Some(ext) = extended_type {
            meta["extended_type"] = json!(ext);
            meta["extended_type_arity"] = json!(extended_arity);
        }
        if extended_is_type_param {
            meta["extended_is_type_param"] = json!(true);
        }
    }
    (signature, meta)
}
/// `_java_erase_type` (Graphify 0.9.112, #5251): a Java type as written,
/// minus generic arguments and whitespace (`List<String>` and
/// `List<Integer>` are one signature, as in Java itself).
pub fn java_erase_type(text: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for ch in text.chars() {
        if ch == '<' {
            depth += 1;
        } else if ch == '>' {
            depth = depth.saturating_sub(1);
        } else if depth == 0 && !ch.is_whitespace() {
            out.push(ch);
        }
    }
    out
}
/// `_java_type_var_bounds` (Graphify 0.9.112, #5251): each type variable in
/// scope at a Java method -> its erased first bound (`Object` without one).
/// The method's own variables and every enclosing type's count; an inner
/// declaration shadows an outer one, and each scope's bounds resolve before
/// an inner scope can shadow a name they use.
pub fn java_type_var_bounds(node: Node<'_>, source: &[u8]) -> BTreeMap<String, String> {
    let mut scopes = vec![];
    let mut cur = Some(node);
    while let Some(c) = cur {
        if matches!(
            c.kind_name(),
            "class_declaration"
                | "interface_declaration"
                | "record_declaration"
                | "enum_declaration"
                | "method_declaration"
                | "constructor_declaration"
        ) {
            scopes.push(c);
        }
        cur = c.parent();
    }
    let mut bounds: BTreeMap<String, String> = BTreeMap::new();
    for owner in scopes.into_iter().rev() {
        let Some(tparams) = children(owner)
            .into_iter()
            .find(|c| c.kind_name() == "type_parameters")
        else {
            continue;
        };
        let mut local: Vec<(String, String)> = vec![];
        for tp in children(tparams) {
            if tp.kind_name() != "type_parameter" {
                continue;
            }
            let Some(name) = children(tp)
                .into_iter()
                .find(|c| c.kind_name() == "type_identifier")
            else {
                continue;
            };
            let first = children(tp)
                .into_iter()
                .find(|c| c.kind_name() == "type_bound")
                .and_then(|b| named(b).into_iter().next());
            let erased = first.map_or_else(
                || "Object".to_string(),
                |f| java_erase_type(&read_text(f, source)),
            );
            let erased = if erased.is_empty() {
                "Object".to_string()
            } else {
                erased
            };
            let name = read_text(name, source);
            match local.iter_mut().find(|(n, _)| *n == name) {
                Some(entry) => entry.1 = erased,
                None => local.push((name, erased)),
            }
        }
        let lookup = |name: &str, bounds: &BTreeMap<String, String>| {
            local
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, b)| b.clone())
                .or_else(|| bounds.get(name).cloned())
        };
        let mut resolved = vec![];
        for (name, bound) in &local {
            let mut erased = bound.clone();
            let mut seen = BTreeSet::from([name.clone()]);
            while !seen.contains(&erased) {
                let Some(next) = lookup(&erased, &bounds) else {
                    break;
                };
                seen.insert(erased.clone());
                erased = next;
            }
            resolved.push((name.clone(), erased));
        }
        bounds.extend(resolved);
    }
    bounds
}
/// `_java_erase_type_var`: `text` with a type variable (or an array of one)
/// replaced by its bound.
fn java_erase_type_var(text: &str, bounds: &BTreeMap<String, String>) -> String {
    let base = text.trim_end_matches(['[', ']', '.']);
    let suffix = &text[base.len()..];
    format!(
        "{}{suffix}",
        bounds.get(base).map(String::as_str).unwrap_or(base)
    )
}
/// `_java_method_signature` (Graphify 0.9.112, #5251): a Java method's erased
/// parameter signature (`"String,int[]"`, type variables replaced by their
/// bounds) and the argument counts it accepts (`arity`, plus `min_arity` and
/// `variadic` for a `T...` parameter).
pub fn java_method_signature(node: Node<'_>, source: &[u8]) -> (String, Value) {
    let bounds = java_type_var_bounds(node, source);
    let mut parts = vec![];
    let mut arity = 0i64;
    let mut variadic = false;
    for c in node
        .child_by_field_name("parameters")
        .map(children)
        .unwrap_or_default()
    {
        if c.kind_name() == "formal_parameter" {
            let mut text = c
                .child_by_field_name("type")
                .map(|t| java_erase_type(&read_text(t, source)))
                .unwrap_or_default();
            if let Some(dims) = c.child_by_field_name("dimensions") {
                text.extend(read_text(dims, source).split_whitespace());
            }
            parts.push(java_erase_type_var(&text, &bounds));
            arity += 1;
        } else if c.kind_name() == "spread_parameter" {
            let text = named(c)
                .into_iter()
                .find(|x| !matches!(x.kind_name(), "modifiers" | "variable_declarator"))
                .map(|t| java_erase_type(&read_text(t, source)))
                .unwrap_or_default();
            parts.push(format!("{}...", java_erase_type_var(&text, &bounds)));
            arity += 1;
            variadic = true;
        }
    }
    let mut meta = json!({"arity": arity});
    if variadic {
        meta["variadic"] = json!(true);
        meta["min_arity"] = json!(arity - 1);
    }
    (parts.join(","), meta)
}
/// `_java_argc`: the argument count of a Java `method_invocation`, `None`
/// for anything else.
pub fn java_argc(call: Node<'_>) -> Option<i64> {
    if call.kind_name() != "method_invocation" {
        return None;
    }
    Some(call.child_by_field_name("arguments").map_or(0, |args| {
        named(args)
            .into_iter()
            .filter(|c| !matches!(c.kind_name(), "line_comment" | "block_comment"))
            .count() as i64
    }))
}
/// `_csharp_explicit_interface_name` (Graphify 0.9.109, #5193): the
/// interface's simple name in an explicit-implementation specifier
/// (`Ns.IStore<int>.` -> `IStore`).
pub fn csharp_explicit_interface_name(specifier: &str) -> String {
    let text = specifier.trim().trim_end_matches('.');
    let mut depth = 0i32;
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth -= 1,
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out.rsplit('.').next().unwrap_or("").trim().to_string()
}
/// `_csharp_argc`: the argument count of a C# invocation, `None` for anything
/// else (an object creation).
pub fn csharp_argc(call: Node<'_>) -> Option<i64> {
    if call.kind_name() != "invocation_expression" {
        return None;
    }
    Some(call.child_by_field_name("arguments").map_or(0, |args| {
        children(args)
            .into_iter()
            .filter(|c| c.kind_name() == "argument")
            .count() as i64
    }))
}
/// `_csharp_creation_argc`: the argument count of a C# `new X(...)`, `new X
/// { ... }` or `: base(...)`; no argument list runs the parameterless
/// constructor (Graphify 0.9.104, #5054).
pub fn csharp_creation_argc(node: Node<'_>) -> i64 {
    node.child_by_field_name("arguments")
        .or_else(|| {
            children(node)
                .into_iter()
                .find(|c| c.kind_name() == "argument_list")
        })
        .map_or(0, |args| {
            children(args)
                .into_iter()
                .filter(|c| c.kind_name() == "argument")
                .count() as i64
        })
}
/// `_csharp_pick_overload`: the one overload a call with `argc` arguments can
/// mean, from `(id, metadata)` of the overloads of one name on one type.
/// Only the count is known at a call site, so two overloads that both accept
/// it (`M(int)` / `M(string)`) stay undecided.
pub fn csharp_pick_overload<'a>(
    overloads: impl IntoIterator<Item = (&'a str, &'a Value)>,
    argc: Option<i64>,
) -> Option<&'a str> {
    let argc = argc?;
    let mut fits = vec![];
    for (id, meta) in overloads {
        let arity = meta["arity"].as_i64()?;
        let low = meta["min_arity"].as_i64().unwrap_or(arity);
        if low <= argc && (argc <= arity || meta["variadic"] == true) {
            fits.push(id);
        }
    }
    (fits.len() == 1).then(|| fits[0])
}
/// `_first_fitting_overload` (Graphify 0.9.130, #5968): the first of
/// `overloads` (in declaration order) a call with `argc` arguments fits, the
/// fallback when [`csharp_pick_overload`] cannot decide: the first declared
/// overload stands for the name, but never one whose parameter count cannot
/// take the call (`build(a, b)` against `build(A)` / `build(A, B)` /
/// `build(A, C)` binds `build(A, B)`).
pub fn first_fitting_overload<'a>(
    overloads: impl IntoIterator<Item = (&'a str, &'a Value)>,
    argc: Option<i64>,
) -> Option<&'a str> {
    let argc = argc?;
    overloads.into_iter().find_map(|(id, meta)| {
        let arity = meta["arity"].as_i64()?;
        let low = meta["min_arity"].as_i64().unwrap_or(arity);
        (low <= argc && (argc <= arity || crate::build::truthy(&meta["variadic"]))).then_some(id)
    })
}
pub fn swift_pre_scan(root: Node<'_>, source: &[u8]) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut protocols = BTreeSet::new();
    let mut classes = BTreeSet::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if n.kind_name() == "protocol_declaration" {
            if let Some(name) = n
                .child_by_field_name("name")
                .or_else(|| first_child(n, &["type_identifier"]))
            {
                let text = read_text(name, source);
                if !text.is_empty() {
                    protocols.insert(text);
                }
            }
        } else if n.kind_name() == "class_declaration"
            && swift_declaration_keyword(n)
                .is_some_and(|k| matches!(k, "class" | "struct" | "enum" | "actor"))
            && let Some(name) = n.child_by_field_name("name")
        {
            let text = read_text(name, source);
            if !text.is_empty() {
                classes.insert(text);
            }
        }
        stack.extend(children(n));
    }
    (protocols, classes)
}
pub fn swift_classify_base(
    name: &str,
    kind: Option<&str>,
    first: bool,
    protocols: &BTreeSet<String>,
    classes: &BTreeSet<String>,
) -> &'static str {
    if protocols.contains(name) {
        return "implements";
    }
    if classes.contains(name) {
        return "inherits";
    }
    if kind.is_some_and(|k| matches!(k, "struct" | "enum" | "extension" | "actor")) {
        "implements"
    } else if first {
        "inherits"
    } else {
        "implements"
    }
}
pub fn swift_user_type_name(node: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    let name = read_text(first_child(node?, &["type_identifier"])?, source);
    (!name.is_empty()).then_some(name)
}
/// `_swift_type_parameters_in_scope` (0.9.89): `struct Stack<Element>`,
/// `func map<R>`; a constraint (`T: Equatable`) is a separate `user_type`.
pub fn swift_type_parameters_in_scope(node: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    type_parameters_in_scope(
        node,
        source,
        "type_parameters",
        &["type_parameter"],
        &["type_identifier"],
    )
}
pub fn swift_collect_type_refs(
    node: Option<Node<'_>>,
    source: &[u8],
    generic: bool,
    out: &mut TypeRefs,
) {
    let Some(n) = node else { return };
    let skip = swift_type_parameters_in_scope(n, source);
    swift_collect_type_refs_in(n, source, generic, out, &skip)
}
fn swift_collect_type_refs_in(
    n: Node<'_>,
    source: &[u8],
    generic: bool,
    out: &mut TypeRefs,
    skip: &BTreeSet<String>,
) {
    // `Self` names the enclosing type, not a corpus symbol: a reference would
    // mint a sourceless `self` stub every `-> Self` method collapses onto
    // (0.9.88, #4382); a generic parameter in scope likewise (0.9.89).
    let push_type = |out: &mut TypeRefs, text: String| {
        if text != "Self" && !skip.contains(&text) {
            push(out, text, generic)
        }
    };
    match n.kind_name() {
        "type_identifier" => push_type(out, read_text(n, source)),
        "user_type" => {
            if let Some(c) = first_child(n, &["type_identifier"]) {
                push_type(out, read_text(c, source))
            }
            for args in children(n)
                .into_iter()
                .filter(|c| c.kind_name() == "type_arguments")
            {
                for arg in named(args) {
                    swift_collect_type_refs_in(arg, source, true, out, skip)
                }
            }
        }
        _ => {
            if n.is_named() {
                for c in named(n) {
                    swift_collect_type_refs_in(c, source, generic, out, skip)
                }
            }
        }
    }
}
pub fn swift_property_type_node(node: Node<'_>) -> Option<Node<'_>> {
    first_child(node, &["type_annotation"])
}
pub fn swift_attribute_type_name(node: Node<'_>, source: &[u8]) -> Option<String> {
    for modifiers in children(node)
        .into_iter()
        .filter(|c| c.kind_name() == "modifiers")
    {
        for attr in children(modifiers)
            .into_iter()
            .filter(|c| c.kind_name() == "attribute")
        {
            if first_child(attr, &["user_type"])
                .is_none_or(|n| read_text(n, source) != "Environment")
            {
                continue;
            }
            let Some(arg) = first_child(attr, &["navigation_expression"]) else {
                continue;
            };
            let parts = named(arg);
            if parts.len() != 2
                || parts[0].kind_name() != "simple_identifier"
                || parts[1].kind_name() != "navigation_suffix"
                || read_text(parts[1], source) != ".self"
            {
                continue;
            }
            let name = read_text(parts[0], source);
            if name.chars().next().is_some_and(char::is_uppercase) {
                return Some(name);
            }
        }
    }
    None
}
pub fn swift_factory_call(node: Node<'_>, source: &[u8]) -> Option<(String, String)> {
    let first = node.child(0)?;
    if first.kind_name() != "navigation_expression" {
        return None;
    }
    let parts = named(first);
    if parts.len() != 2
        || parts[0].kind_name() != "simple_identifier"
        || parts[1].kind_name() != "navigation_suffix"
    {
        return None;
    }
    let head = read_text(parts[0], source);
    if !head.chars().next().is_some_and(char::is_uppercase) {
        return None;
    }
    let name = read_text(first_child(parts[1], &["simple_identifier"])?, source);
    (!name.is_empty()).then_some((head, name))
}
pub fn swift_property_name(node: Node<'_>, source: &[u8]) -> Option<String> {
    for c in children(node) {
        if c.kind_name() == "pattern"
            && let Some(n) = first_child(c, &["simple_identifier"])
        {
            return Some(read_text(n, source));
        }
        if c.kind_name() == "simple_identifier" {
            return Some(read_text(c, source));
        }
    }
    None
}
pub fn swift_constructor_type(node: Node<'_>, source: &[u8]) -> Option<String> {
    let n = node.child(0)?;
    if n.kind_name() == "navigation_expression" {
        // `Outer.Builder()` constructs the nested type (Graphify 0.9.110,
        // #5185).
        return swift_receiver_name(Some(n), source).filter(|name| name.contains('.'));
    }
    if n.kind_name() != "simple_identifier" {
        return None;
    }
    let text = read_text(n, source);
    text.chars()
        .next()
        .is_some_and(char::is_uppercase)
        .then_some(text)
}
/// `_swift_receiver_type_name`: the dotted name of a declared type
/// (`Outer.Builder`), seen through optionals and annotations (Graphify
/// 0.9.110, #5185).
pub fn swift_receiver_type_name(node: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    let n = node?;
    match n.kind_name() {
        "user_type" => {
            let names: Vec<String> = children(n)
                .into_iter()
                .filter(|c| c.kind_name() == "type_identifier")
                .map(|c| read_text(c, source))
                .collect();
            (!names.is_empty()).then(|| names.join("."))
        }
        "type_annotation" | "optional_type" | "implicitly_unwrapped_optional_type" => named(n)
            .into_iter()
            .find_map(|c| swift_receiver_type_name(Some(c), source)),
        _ => None,
    }
}
pub fn swift_receiver_name(node: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    let n = node?;
    if n.kind_name() == "simple_identifier" {
        return Some(read_text(n, source));
    }
    if n.kind_name() == "navigation_expression" {
        // An all-uppercase chain names a nested type (`Outer.Builder`,
        // Graphify 0.9.110, #5185).
        let mut names = vec![];
        let mut stack = vec![n];
        let mut complete = true;
        while let Some(c) = stack.pop() {
            match c.kind_name() {
                "simple_identifier" => names.push(read_text(c, source)),
                "navigation_expression" | "navigation_suffix" => {
                    stack.extend(named(c).into_iter().rev());
                }
                _ => {
                    complete = false;
                    break;
                }
            }
        }
        if complete
            && !names.is_empty()
            && names
                .iter()
                .all(|name| name.chars().next().is_some_and(char::is_uppercase))
        {
            return Some(names.join("."));
        }
    }
    if n.kind_name() == "navigation_expression"
        && let Some(head) = n.child(0)
    {
        if head.kind_name() == "simple_identifier" {
            return Some(read_text(head, source));
        }
        if head.kind_name() == "self_expression" {
            for c in children(n)
                .into_iter()
                .filter(|c| c.kind_name() == "navigation_suffix")
            {
                if let Some(n) = first_child(c, &["simple_identifier"]) {
                    return Some(read_text(n, source));
                }
            }
        }
    }
    None
}
pub fn c_collect_type_refs(
    node: Option<Node<'_>>,
    source: &[u8],
    generic: bool,
    out: &mut TypeRefs,
) {
    let Some(n) = node else { return };
    if set("_C_PRIMITIVE_TYPE_NODES").contains(n.kind_name()) {
        return;
    }
    if n.kind_name() == "type_identifier" {
        push(out, read_text(n, source), generic)
    } else if matches!(
        n.kind_name(),
        "pointer_declarator"
            | "reference_declarator"
            | "array_declarator"
            | "type_qualifier"
            | "type_descriptor"
            | "abstract_pointer_declarator"
            | "abstract_reference_declarator"
            | "abstract_array_declarator"
    ) {
        for c in named(n) {
            c_collect_type_refs(Some(c), source, generic, out)
        }
    }
}
/// `_cpp_type_parameters_in_scope` (0.9.89): the type parameters of every
/// enclosing `template<typename T, class... Us>`; a non-type parameter
/// (`int N`) is a value and is left alone.
pub fn cpp_type_parameters_in_scope(node: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    // A defaulted parameter (`class T = int`) binds too, and a
    // template-template parameter binds its own name (Graphify 0.9.106,
    // c848ea2a, 1e4077fb).
    const PARAMETERS: [&str; 3] = [
        "type_parameter_declaration",
        "optional_type_parameter_declaration",
        "variadic_type_parameter_declaration",
    ];
    let mut names = BTreeSet::new();
    let mut scope = Some(node);
    while let Some(n) = scope {
        for child in children(n)
            .into_iter()
            .filter(|c| c.kind_name() == "template_parameter_list")
        {
            for param in children(child) {
                let param = if param.kind_name() == "template_template_parameter_declaration" {
                    children(param)
                        .into_iter()
                        .find(|c| PARAMETERS.contains(&c.kind_name()))
                } else {
                    Some(param)
                };
                let Some(param) = param.filter(|p| PARAMETERS.contains(&p.kind_name())) else {
                    continue;
                };
                if let Some(sub) = first_child(param, &["type_identifier"]) {
                    let name = read_text(sub, source);
                    if !name.is_empty() {
                        names.insert(name);
                    }
                }
            }
        }
        scope = n.parent();
    }
    names
}
/// `_CPP_DIALECT_TYPE_QUALIFIERS` (Graphify 0.9.93, #4550): GPU C++ dialects
/// route through the C++ extractor, but their address-space, execution-space
/// and function qualifiers are not C++, and tree-sitter-cpp reads a leading
/// `kernel` / `__global__` as the declaration's type. They are legal
/// identifiers in plain C++, so the filter is keyed by file extension.
pub fn cpp_dialect_qualifiers(path: &str) -> &'static [&'static str] {
    let suffix =
        crate::path_syntax::suffix(path.rsplit(['/', '\\']).next().unwrap_or("")).to_lowercase();
    match suffix.as_str() {
        ".metal" => &[
            "kernel",
            "vertex",
            "fragment",
            "device",
            "constant",
            "threadgroup",
            "threadgroup_imageblock",
            "thread",
            "ray_data",
            "object_data",
        ],
        ".cu" | ".cuh" => &[
            "__global__",
            "__device__",
            "__host__",
            "__shared__",
            "__constant__",
            "__managed__",
            "__restrict__",
            "__forceinline__",
            "__noinline__",
            "__grid_constant__",
            "__launch_bounds__",
        ],
        _ => &[],
    }
}
/// The role prefix of a type reference written `std::`-qualified
/// (`_CppStdName`, Graphify 0.9.112, #5219): the label stays the tail, but
/// the reference gets a stub of its own that the corpus rewire skips.
pub const CPP_STD_ROLE: &str = "std:";
/// The role prefix of a type reference written with a project qualifier
/// (`_CppQualifiedName`, Graphify 0.9.127, #5219): the role reads
/// `cppq:<role>:<qualifier>` and the name stays the tail. When no local
/// declaration matches, the reference gets a stub carrying the qualifier,
/// and the corpus rewire binds that stub only to a definition whose
/// qualified name ends with `<qualifier>::<name>`.
pub const CPP_QUALIFIED_ROLE: &str = "cppq:";
/// `_cpp_qualified_matches`: whether a definition's qualified name
/// `ns::Clock::duration` is what `Clock::duration` names: equal, or ending
/// with it at a `::` boundary.
pub fn cpp_qualified_matches(qualified: &str, qualifier: &str, name: &str) -> bool {
    let wanted = format!("{qualifier}::{name}");
    qualified == wanted || qualified.ends_with(&format!("::{wanted}"))
}
/// `_cpp_scope_path`: `a` for a plain identifier scope of a qualified name;
/// a template scope contributes its base name (`Box<T>::item` -> `Box`).
/// None for any other form.
fn cpp_scope_path(scope: Node<'_>, source: &[u8]) -> Option<String> {
    let base = match scope.kind_name() {
        "namespace_identifier" | "type_identifier" => Some(scope),
        "template_type" => scope.child_by_field_name("name"),
        _ => None,
    }?;
    Some(read_text(base, source)).filter(|t| !t.is_empty())
}
/// `_cpp_namespace_aliases`: `namespace N = outer::net;` declared anywhere in
/// a file -> `{"N": "outer::net"}`. An alias bound to different targets
/// within the file is left out: which one a use means depends on scope, so
/// it stays unresolved rather than guessed (Graphify 0.9.127, #5219).
pub fn cpp_namespace_aliases(root: Node<'_>, source: &[u8]) -> BTreeMap<String, String> {
    let mut found: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind_name() == "namespace_alias_definition" {
            if let Some(name) = node.child_by_field_name("name")
                && let Some(target) = named(node).into_iter().find(|c| {
                    c.start_byte() > name.end_byte()
                        && matches!(
                            c.kind_name(),
                            "namespace_identifier" | "nested_namespace_specifier"
                        )
                })
            {
                let text = read_text(target, source)
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect::<String>();
                let text = text.trim_start_matches(':');
                if !text.is_empty() {
                    found
                        .entry(read_text(name, source))
                        .or_default()
                        .insert(text.to_string());
                }
            }
            continue;
        }
        stack.extend(children(node));
    }
    found
        .into_iter()
        .filter(|(_, targets)| targets.len() == 1)
        .filter_map(|(alias, targets)| targets.into_iter().next().map(|t| (alias, t)))
        .collect()
}
/// `_cpp_expand_namespace_alias`: `N::sub` with `N` an alias of
/// `outer::net` -> `outer::net::sub`. Chained aliases expand in turn; a
/// cycle stops after a bounded number of steps.
pub fn cpp_expand_namespace_alias(qualifier: &str, aliases: &BTreeMap<String, String>) -> String {
    let mut qualifier = qualifier.to_string();
    for _ in 0..8 {
        let (head, rest) = match qualifier.split_once("::") {
            Some((head, rest)) => (head, Some(rest)),
            None => (qualifier.as_str(), None),
        };
        let Some(target) = aliases.get(head) else {
            break;
        };
        qualifier = match rest {
            Some(rest) => format!("{target}::{rest}"),
            None => target.clone(),
        };
    }
    qualifier
}
pub fn cpp_collect_type_refs(
    node: Option<Node<'_>>,
    source: &[u8],
    generic: bool,
    out: &mut TypeRefs,
    dialect: &[&str],
) {
    let Some(n) = node else { return };
    if set("_C_PRIMITIVE_TYPE_NODES").contains(n.kind_name()) {
        return;
    }
    let skip = cpp_type_parameters_in_scope(n, source);
    cpp_collect_type_refs_in(n, source, generic, out, &skip, dialect)
}
fn cpp_collect_type_refs_in(
    n: Node<'_>,
    source: &[u8],
    generic: bool,
    out: &mut TypeRefs,
    skip: &BTreeSet<String>,
    dialect: &[&str],
) {
    if set("_C_PRIMITIVE_TYPE_NODES").contains(n.kind_name()) {
        return;
    }
    let push_type = |out: &mut TypeRefs, text: String| {
        if !skip.contains(&text) && !dialect.contains(&text.as_str()) {
            push(out, text, generic)
        }
    };
    match n.kind_name() {
        "type_identifier" => push_type(out, read_text(n, source)),
        "qualified_identifier" => {
            let mut name = n.child_by_field_name("name");
            if n.child_by_field_name("scope")
                .is_some_and(|scope| read_text(scope, source) == "std")
            {
                // `std::chrono::seconds`, `std::vector<HttpClient>`: the name
                // is the standard library's, never a project symbol; its
                // template arguments are still the project's own types
                // (Graphify 0.9.112, #5219).
                while let Some(q) = name.filter(|q| q.kind_name() == "qualified_identifier") {
                    name = q.child_by_field_name("name");
                }
                let Some(name) = name else { return };
                let push_std = |out: &mut TypeRefs, text: String| {
                    if !text.is_empty() && !dialect.contains(&text.as_str()) {
                        out.push((text, format!("{CPP_STD_ROLE}{}", role(generic))));
                    }
                };
                match name.kind_name() {
                    "type_identifier" => push_std(out, read_text(name, source)),
                    "template_type" => {
                        let base = name.child_by_field_name("name");
                        push_std(out, base.map(|b| read_text(b, source)).unwrap_or_default());
                        if let Some(args) = name.child_by_field_name("arguments") {
                            for c in named(args) {
                                cpp_collect_type_refs_in(c, source, true, out, skip, dialect)
                            }
                        }
                    }
                    _ => {}
                }
                return;
            }
            // `Clock::duration`, `net::Conn`, `a::b::C<int>`: keep the
            // written qualifier with the tail, so a bare-name match elsewhere
            // in the corpus (a field `duration` in an unrelated struct)
            // cannot claim it (Graphify 0.9.127, #5219).
            let mut scopes: Vec<String> = vec![];
            let mut scope_node = n.child_by_field_name("scope");
            let mut name_node = name;
            while let (Some(scope), Some(nm)) = (scope_node, name_node) {
                let Some(part) = cpp_scope_path(scope, source).filter(|p| !skip.contains(p)) else {
                    scopes.clear();
                    break;
                };
                scopes.push(part);
                if nm.kind_name() != "qualified_identifier" {
                    break;
                }
                scope_node = nm.child_by_field_name("scope");
                name_node = nm.child_by_field_name("name");
            }
            if let Some(nm) = name_node.filter(|nm| {
                !scopes.is_empty() && matches!(nm.kind_name(), "type_identifier" | "template_type")
            }) {
                let qualifier = scopes.join("::");
                let base = if nm.kind_name() == "type_identifier" {
                    Some(nm)
                } else {
                    nm.child_by_field_name("name")
                };
                let text = base.map(|b| read_text(b, source)).unwrap_or_default();
                if !text.is_empty() && !dialect.contains(&text.as_str()) {
                    out.push((
                        text,
                        format!("{CPP_QUALIFIED_ROLE}{}:{qualifier}", role(generic)),
                    ));
                }
                if nm.kind_name() == "template_type"
                    && let Some(args) = nm.child_by_field_name("arguments")
                {
                    for c in named(args) {
                        cpp_collect_type_refs_in(c, source, true, out, skip, dialect)
                    }
                }
                return;
            }
            if let Some(name) = name {
                cpp_collect_type_refs_in(name, source, generic, out, skip, dialect)
            }
        }
        "template_type" => {
            if let Some(name) = n.child_by_field_name("name") {
                push_type(out, read_text(name, source))
            }
            if let Some(args) = n.child_by_field_name("arguments") {
                for c in named(args) {
                    cpp_collect_type_refs_in(c, source, true, out, skip, dialect)
                }
            }
        }
        "type_descriptor"
        | "pointer_declarator"
        | "reference_declarator"
        | "array_declarator"
        | "type_qualifier"
        | "abstract_pointer_declarator"
        | "abstract_reference_declarator"
        | "abstract_array_declarator" => {
            for c in named(n) {
                cpp_collect_type_refs_in(c, source, generic, out, skip, dialect)
            }
        }
        _ => {}
    }
}
/// `_cpp_declarator_type_name`: the name a typedef declarator introduces
/// (`Handle`, `*HandlePtr`, `(*Fn)(int)`, `Arr[4]`).
pub fn cpp_declarator_type_name(declarator: Node<'_>, source: &[u8]) -> Option<String> {
    let mut node = Some(declarator);
    while let Some(n) = node.filter(|n| n.kind_name() != "type_identifier") {
        let mut inner = n.child_by_field_name("declarator");
        if inner.is_none() && n.kind_name() == "parenthesized_declarator" {
            inner = named(n).into_iter().next();
        }
        node = inner;
    }
    node.map(|n| read_text(n, source))
}
/// `_cpp_type_last_name`: `Bar` for `ns::Bar` or `ns::Bar<T>`.
fn cpp_type_last_name(type_node: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    let mut node = type_node;
    if let Some(n) = node.filter(|n| n.kind_name() == "type_descriptor") {
        node = n.child_by_field_name("type");
    }
    node.filter(|n| n.kind_name() == "qualified_identifier")?;
    while let Some(n) = node.filter(|n| n.kind_name() == "qualified_identifier") {
        node = n.child_by_field_name("name");
    }
    if let Some(n) = node.filter(|n| n.kind_name() == "template_type") {
        node = n.child_by_field_name("name");
    }
    node.map(|n| read_text(n, source))
}
/// `_cpp_alias_names` (Graphify 0.9.95, #4580): the type names a namespace- or
/// file-scope `using X = ...;` or `typedef ... X;` declares. A member alias in
/// a class is not one (C++ member ids are not class-qualified, so they would
/// fold into one hub), nor the struct a C-style `typedef struct Foo {...} Foo;`
/// names, nor a same-name re-export (`using Bar = ns::Bar;`). An include guard
/// or `#if` block is a wrapper, not a scope.
pub fn cpp_alias_names(node: Node<'_>, source: &[u8]) -> Vec<String> {
    let mut scope = node.parent();
    while let Some(s) = scope.filter(|s| {
        s.kind_name() == "template_declaration" || s.kind_name().starts_with("preproc_")
    }) {
        scope = s.parent();
    }
    if !scope.is_some_and(|s| matches!(s.kind_name(), "translation_unit" | "declaration_list")) {
        return vec![];
    }
    let target = node.child_by_field_name("type");
    let candidates: Vec<Option<String>> = if node.kind_name() == "alias_declaration" {
        node.child_by_field_name("name")
            .map(|n| read_text(n, source))
            .into_iter()
            .map(Some)
            .collect()
    } else {
        let mut cursor = node.walk();
        node.children_by_field_name("declarator", &mut cursor)
            .map(|d| cpp_declarator_type_name(d, source))
            .collect()
    };
    let mut seen: BTreeSet<String> = cpp_type_last_name(target, source).into_iter().collect();
    if let Some(t) = target.filter(|t| {
        matches!(
            t.kind_name(),
            "struct_specifier" | "class_specifier" | "union_specifier" | "enum_specifier"
        )
    }) && let Some(name) = t.child_by_field_name("name")
    {
        seen.insert(read_text(name, source));
    }
    let mut names = vec![];
    for name in candidates.into_iter().flatten() {
        if !name.is_empty() && seen.insert(name.clone()) {
            names.push(name);
        }
    }
    names
}
/// `_scala_type_parameters_in_scope` (0.9.89): `class Box[T]`, `def map[R]`,
/// variance-annotated `[+A]`/`[-B]` (the name one level deeper); a bound
/// names a real type and is not a parameter.
pub fn scala_type_parameters_in_scope(node: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut scope = Some(node);
    while let Some(n) = scope {
        for child in children(n)
            .into_iter()
            .filter(|c| c.kind_name() == "type_parameters")
        {
            for param in children(child) {
                let name = match param.kind_name() {
                    "identifier" | "type_identifier" => Some(param),
                    "covariant_type_parameter" | "contravariant_type_parameter" => children(param)
                        .into_iter()
                        .find(|c| matches!(c.kind_name(), "identifier" | "type_identifier")),
                    _ => None,
                };
                if let Some(name) = name.map(|c| read_text(c, source)).filter(|t| !t.is_empty()) {
                    names.insert(name);
                }
            }
        }
        scope = n.parent();
    }
    names
}
pub fn scala_collect_type_refs(
    node: Option<Node<'_>>,
    source: &[u8],
    generic: bool,
    out: &mut TypeRefs,
) {
    let Some(n) = node else { return };
    let skip = scala_type_parameters_in_scope(n, source);
    scala_collect_type_refs_in(n, source, generic, out, &skip)
}
fn scala_collect_type_refs_in(
    n: Node<'_>,
    source: &[u8],
    generic: bool,
    out: &mut TypeRefs,
    skip: &BTreeSet<String>,
) {
    let push_type = |out: &mut TypeRefs, text: String| {
        if !skip.contains(&text) {
            push(out, text, generic)
        }
    };
    match n.kind_name() {
        "type_identifier" => push_type(out, read_text(n, source)),
        "generic_type" => {
            if let Some(base) = n
                .child_by_field_name("type")
                .or_else(|| first_child(n, &["type_identifier"]))
                && base.kind_name() == "type_identifier"
            {
                push_type(out, read_text(base, source))
            }
            for args in children(n)
                .into_iter()
                .filter(|c| c.kind_name() == "type_arguments")
            {
                for c in named(args) {
                    scala_collect_type_refs_in(c, source, true, out, skip)
                }
            }
        }
        // `os: Opt*` and the by-name `o: => Opt` wrap the parameter type
        // (Graphify 0.9.109, #4638).
        "compound_type"
        | "infix_type"
        | "function_type"
        | "tuple_type"
        | "annotated_type"
        | "projected_type"
        | "match_type"
        | "type_case_clause"
        | "repeated_parameter_type"
        | "lazy_parameter_type" => {
            for c in named(n) {
                scala_collect_type_refs_in(c, source, generic, out, skip)
            }
        }
        _ => {}
    }
}
/// The types a `type_parameters` node's context bounds name, recursing into
/// a higher-kinded parameter's own brackets (`F[_]: Async: Temporal`).
pub fn scala_collect_context_bounds(tp: Node<'_>, source: &[u8], out: &mut TypeRefs) {
    for c in children(tp) {
        match c.kind_name() {
            "type_parameters" => scala_collect_context_bounds(c, source, out),
            "context_bound" => {
                scala_collect_type_refs(c.child_by_field_name("type"), source, false, out)
            }
            _ => {}
        }
    }
}
/// `_scala_given_synthetic_name` (0.9.85, #4130): a stable label for an
/// anonymous Scala 3 given (`given Show[Int] with`), from the implemented
/// type's base name, so its members stay scoped to the given.
pub fn scala_given_synthetic_name(node: Node<'_>, source: &[u8]) -> String {
    for c in children(node) {
        let base = match c.kind_name() {
            "generic_type" => children(c).into_iter().find(|cc| {
                matches!(
                    cc.kind_name(),
                    "type_identifier" | "stable_type_identifier" | "identifier"
                )
            }),
            "type_identifier" | "stable_type_identifier" => Some(c),
            _ => None,
        };
        if let Some(base) = base {
            let text = read_text(base, source);
            let text = text.trim_matches(crate::dedup_strings::whitespace);
            if !text.is_empty() {
                return format!("given {text}");
            }
        }
    }
    "given".into()
}
/// `_python_class_ref` (0.9.80, #4198): the single class a Python annotation
/// or constructor callee names. `Request`, `httpx.Request`, `"Request"`,
/// `Optional[Request]` and `Request | None` all name `Request`; a container,
/// a union of two classes or a lowercase callee names none.
pub fn python_class_ref(node: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    let node = node?;
    let upper = |s: &str| s.chars().next().is_some_and(char::is_uppercase);
    match node.kind_name() {
        "type" => {
            let parts = named(node);
            if parts.len() == 1 {
                python_class_ref(Some(parts[0]), source)
            } else {
                None
            }
        }
        "identifier" => Some(read_text(node, source)).filter(|name| upper(name)),
        "attribute" => python_class_ref(node.child_by_field_name("attribute"), source),
        "string" => {
            let text = read_text(node, source);
            let name = text
                .trim_matches(['"', '\''])
                .rsplit('.')
                .next()
                .unwrap_or("")
                .trim_matches(crate::dedup_strings::whitespace)
                .to_string();
            (crate::extract_python::is_identifier(&name) && upper(&name)).then_some(name)
        }
        "subscript" => {
            let value = node.child_by_field_name("value")?;
            let subs = node
                .children_by_field_name("subscript", &mut node.walk())
                .collect::<Vec<_>>();
            if read_text(value, source).rsplit('.').next() == Some("Optional") && subs.len() == 1 {
                python_class_ref(Some(subs[0]), source)
            } else {
                None
            }
        }
        "generic_type" => {
            let parts = named(node);
            if parts.len() == 2
                && parts[0].kind_name() == "identifier"
                && read_text(parts[0], source) == "Optional"
                && parts[1].kind_name() == "type_parameter"
            {
                let inner = named(parts[1]);
                if inner.len() == 1 {
                    return python_class_ref(Some(inner[0]), source);
                }
            }
            None
        }
        "binary_operator" => {
            let left = node.child_by_field_name("left");
            let right = node.child_by_field_name("right");
            if right.is_some_and(|r| r.kind_name() == "none") {
                return python_class_ref(left, source);
            }
            if left.is_some_and(|l| l.kind_name() == "none") {
                return python_class_ref(right, source);
            }
            None
        }
        _ => None,
    }
}
/// The type names of a function's annotated parameters.
#[cfg(test)]
fn python_collect_param_refs(node: Option<Node<'_>>, source: &[u8]) -> TypeRefs {
    python_collect_written_param_refs(node, source)
        .into_iter()
        .map(|(name, role)| (python_name_tail(&name).to_string(), role))
        .collect()
}
/// The type names of a function's annotated parameters, as written.
pub fn python_collect_written_param_refs(node: Option<Node<'_>>, source: &[u8]) -> TypeRefs {
    let mut out = vec![];
    if let Some(n) = node {
        let skip = python_type_parameters_in_scope(n, source);
        for child in children(n)
            .into_iter()
            .filter(|c| matches!(c.kind_name(), "typed_parameter" | "typed_default_parameter"))
        {
            python_collect_type_refs_with(
                child.child_by_field_name("type"),
                source,
                false,
                &mut out,
                &skip,
            )
        }
    }
    out
}
pub fn python_param_names(node: Option<Node<'_>>, source: &[u8]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(n) = node else { return out };
    for c in children(n) {
        let name = match c.kind_name() {
            "identifier" => Some(c),
            "typed_parameter"
            | "default_parameter"
            | "typed_default_parameter"
            | "list_splat_pattern"
            | "dictionary_splat_pattern" => c
                .child_by_field_name("name")
                .or_else(|| first_child(c, &["identifier"])),
            _ => None,
        };
        if let Some(n) = name {
            out.insert(read_text(n, source));
        }
    }
    out
}
#[cfg(test)]
mod python_type_ref_tests {
    use super::*;
    fn refs(src: &str) -> Vec<(String, String)> {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_python::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(src, None).unwrap();
        let func = tree.root_node().child(0).unwrap();
        let mut out = vec![];
        python_collect_type_refs(
            func.child_by_field_name("return_type"),
            src.as_bytes(),
            false,
            &mut out,
        );
        out.extend(python_collect_param_refs(
            func.child_by_field_name("parameters"),
            src.as_bytes(),
        ));
        out
    }
    fn s(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }
    // Since Graphify 0.9.106 (#5113) a subscript's value is walked once, as
    // the type; before, upstream's identity test never matched and the value
    // was emitted a second time as a generic argument.
    #[test]
    fn attribute_subscript_emits_value_once() {
        assert_eq!(
            refs("def f() -> typing.ItemsView[str, str]: pass"),
            s(&[("ItemsView", "type")])
        );
        assert_eq!(
            refs("def f() -> a.B[C, D.E[F]]: pass"),
            s(&[
                ("B", "type"),
                ("C", "generic_arg"),
                ("E", "generic_arg"),
                ("F", "generic_arg"),
            ])
        );
        assert_eq!(
            refs("def f(x: a.B[C]) -> None: pass"),
            s(&[("B", "type"), ("C", "generic_arg")])
        );
    }
    #[test]
    fn identifier_generics_and_containers_are_unchanged() {
        assert_eq!(
            refs("def f() -> Foo[T]: pass"),
            s(&[("Foo", "type"), ("T", "generic_arg")])
        );
        assert_eq!(
            refs("def f() -> list[Foo]: pass"),
            s(&[("Foo", "generic_arg")])
        );
        assert_eq!(
            refs("def f(x: Mapping[str, Foo[T]]) -> None: pass"),
            s(&[("Foo", "generic_arg"), ("T", "generic_arg")])
        );
    }
}
/// `_KOTLIN_MEMBER_BODY_TYPES`: the bodies whose functions are members.
const KOTLIN_MEMBER_BODY_TYPES: [&str; 2] = ["class_body", "enum_class_body"];
/// The basic types a Kotlin literal argument has (Graphify 0.9.132, #6118).
const KOTLIN_LITERAL_TYPES: [&str; 9] = [
    "Int", "Long", "Short", "Byte", "Double", "Float", "String", "Char", "Boolean",
];
/// `_KOTLIN_LITERAL_FITS`: the parameter types a literal of each type fits;
/// an integer literal also fits the narrower and wider integer types when
/// that is the expected type, though Kotlin prefers the exact one.
fn kotlin_literal_fits(literal: &str) -> &'static [&'static str] {
    match literal {
        "Int" => &["Int", "Long", "Short", "Byte"],
        "Long" => &["Long"],
        "Double" => &["Double"],
        "Float" => &["Float"],
        "String" => &["String"],
        "Char" => &["Char"],
        "Boolean" => &["Boolean"],
        _ => &[],
    }
}
/// `_KOTLIN_INT_RANGES`.
fn kotlin_int_range(ty: &str) -> Option<(i128, i128)> {
    match ty {
        "Byte" => Some((-(1 << 7), (1 << 7) - 1)),
        "Short" => Some((-(1 << 15), (1 << 15) - 1)),
        "Int" => Some((-(1 << 31), (1 << 31) - 1)),
        _ => None,
    }
}
/// The parameters of a Kotlin function, in order: names, types (`vararg `
/// prefixed) and whether each must be passed (no default, not `vararg`).
#[derive(Clone, Debug, Default)]
pub struct KotlinParams {
    pub names: Vec<String>,
    pub types: Vec<String>,
    pub required: Vec<bool>,
}
/// One parameter of a Kotlin `function_value_parameters`: its name, type
/// text (whitespace removed), `vararg` and default flags.
fn kotlin_parameters(node: Node<'_>, source: &[u8]) -> Vec<(String, String, bool, bool)> {
    let Some(params) = first_child(node, &["function_value_parameters"]) else {
        return vec![];
    };
    let kids = children(params);
    let mut out = vec![];
    let mut pending_vararg = false;
    for (i, c) in kids.iter().enumerate() {
        match c.kind_name() {
            "parameter_modifiers" => {
                pending_vararg = children(*c).iter().any(|m| {
                    m.kind_name() == "parameter_modifier"
                        && read_text(*m, source).trim() == "vararg"
                });
            }
            "parameter" => {
                let parts = children(*c);
                let type_text = parts
                    .iter()
                    .find(|x| {
                        x.is_named() && !matches!(x.kind_name(), "identifier" | "simple_identifier")
                    })
                    .map(|t| read_text(*t, source).split_whitespace().collect::<String>())
                    .unwrap_or_default();
                let name = parts
                    .iter()
                    .find(|x| matches!(x.kind_name(), "identifier" | "simple_identifier"))
                    .map(|x| read_text(*x, source).trim().to_string())
                    .unwrap_or_default();
                // The default follows the parameter node; accept it inside too.
                let has_default = kids.get(i + 1).is_some_and(|n| n.kind_name() == "=")
                    || parts.iter().any(|x| x.kind_name() == "=");
                out.push((name, type_text, pending_vararg, has_default));
                pending_vararg = false;
            }
            _ => {}
        }
    }
    out
}
/// `_kotlin_function_signature` (Graphify 0.9.132, #6118): the parameter
/// type signature that tells a Kotlin function's overloads apart
/// (`String,Int,vararg Int`, `Recv.` before an extension's, `companion `
/// before a companion member's), and the argument counts it accepts
/// (`arity`, `min_arity` with defaults or a `vararg`, `variadic`).
pub fn kotlin_function_signature(node: Node<'_>, source: &[u8]) -> (String, Value) {
    let mut parts = vec![];
    let (mut arity, mut required, mut variadic) = (0i64, 0i64, false);
    for (_, text, vararg, has_default) in kotlin_parameters(node, source) {
        if vararg {
            parts.push(format!("vararg {text}"));
            variadic = true;
        } else {
            parts.push(text);
            if !has_default {
                required += 1;
            }
        }
        arity += 1;
    }
    let mut meta = json!({"arity": arity});
    if variadic {
        meta["variadic"] = json!(true);
    }
    if variadic || required != arity {
        meta["min_arity"] = json!(required);
    }
    let mut signature = parts.join(",");
    // `fun String.greet()` and `fun Int.greet()` can sit side by side.
    let kids = children(node);
    if let Some(dot) = kids.iter().position(|c| c.kind_name() == ".")
        && dot > 0
        && kids[dot - 1].is_named()
    {
        let receiver = read_text(kids[dot - 1], source)
            .split_whitespace()
            .collect::<String>();
        signature = format!("{receiver}.{signature}");
    }
    // A companion `fun clear()` may sit beside the class's own `fun clear()`.
    if let Some(body) = node.parent()
        && KOTLIN_MEMBER_BODY_TYPES.contains(&body.kind_name())
        && body
            .parent()
            .is_some_and(|p| p.kind_name() == "companion_object")
    {
        signature = format!("companion {signature}");
    }
    (signature, meta)
}
/// The parameter names, types and required flags of a Kotlin function.
pub fn kotlin_params(node: Node<'_>, source: &[u8]) -> KotlinParams {
    let mut out = KotlinParams::default();
    for (name, text, vararg, has_default) in kotlin_parameters(node, source) {
        out.names.push(name);
        out.types.push(if vararg {
            format!("vararg {text}")
        } else {
            text
        });
        out.required.push(!has_default && !vararg);
    }
    out
}
/// `_kotlin_is_lambda_wrapper`: the `call_expression` a bare trailing
/// lambda adds around a call.
fn kotlin_is_lambda_wrapper(node: Node<'_>) -> bool {
    let kids = children(node);
    node.kind_name() == "call_expression"
        && kids.len() == 2
        && kids[0].kind_name() == "call_expression"
        && kids[1].kind_name() == "annotated_lambda"
}
/// The outermost call a bare trailing lambda wraps `call` in.
fn kotlin_outer_call(mut call: Node<'_>) -> Node<'_> {
    while let Some(parent) = call.parent()
        && kotlin_is_lambda_wrapper(parent)
        && children(parent).first() == Some(&call)
    {
        call = parent;
    }
    call
}
/// `_kotlin_argc` (Graphify 0.9.132, #6118): the argument count of a
/// Kotlin `call_expression`, a trailing lambda included; `None` for a
/// spread (`run(*items)`) or anything else.
pub fn kotlin_argc(call: Node<'_>) -> Option<i64> {
    if call.kind_name() != "call_expression" {
        return None;
    }
    let mut current = Some(kotlin_outer_call(call));
    let mut argc = 0;
    while let Some(level) = current {
        let mut inner = None;
        for c in children(level) {
            match c.kind_name() {
                "call_expression" if kotlin_is_lambda_wrapper(level) => inner = Some(c),
                "value_arguments" => {
                    for a in children(c)
                        .into_iter()
                        .filter(|a| a.kind_name() == "value_argument")
                    {
                        if children(a)
                            .iter()
                            .any(|x| matches!(x.kind_name(), "*" | "spread_expression"))
                        {
                            return None;
                        }
                        argc += 1;
                    }
                }
                "annotated_lambda" => argc += 1,
                _ => {}
            }
        }
        current = inner;
    }
    Some(argc)
}
/// `_kotlin_in_companion`: whether `node` sits in a companion object
/// rather than its class.
pub fn kotlin_in_companion(node: Node<'_>) -> bool {
    let mut n = node.parent();
    while let Some(p) = n {
        match p.kind_name() {
            "companion_object" => return true,
            "class_declaration" | "object_declaration" | "object_literal" => return false,
            _ => n = p.parent(),
        }
    }
    false
}
/// One value argument of a Kotlin call: a spread (`*items`) or its
/// expression.
#[derive(Clone, Copy)]
enum KotlinArg<'t> {
    Spread,
    Expr(Option<Node<'t>>),
}
type KotlinArgs<'t> = (Vec<(Option<String>, KotlinArg<'t>)>, usize);
/// `_kotlin_call_args`: the value arguments of a Kotlin call as `(name,
/// argument)` (`None` for a positional one) and its trailing lambda count.
fn kotlin_call_args<'t>(call: Node<'t>, source: &[u8]) -> Option<KotlinArgs<'t>> {
    if call.kind_name() != "call_expression" {
        return None;
    }
    let mut levels = vec![];
    let mut current = Some(kotlin_outer_call(call));
    while let Some(level) = current {
        levels.push(level);
        current = kotlin_is_lambda_wrapper(level)
            .then(|| children(level).first().copied())
            .flatten();
    }
    let mut args = vec![];
    let mut lambdas = 0;
    for level in levels.into_iter().rev() {
        for c in children(level) {
            match c.kind_name() {
                "annotated_lambda" => lambdas += 1,
                "value_arguments" => {
                    for a in children(c)
                        .into_iter()
                        .filter(|a| a.kind_name() == "value_argument")
                    {
                        let kids = children(a);
                        if kids
                            .iter()
                            .any(|x| matches!(x.kind_name(), "*" | "spread_expression"))
                        {
                            args.push((None, KotlinArg::Spread));
                        } else if kids.len() >= 3
                            && kids[1].kind_name() == "="
                            && matches!(kids[0].kind_name(), "identifier" | "simple_identifier")
                        {
                            args.push((
                                Some(read_text(kids[0], source).trim().to_string()),
                                KotlinArg::Expr(Some(kids[2])),
                            ));
                        } else {
                            args.push((
                                None,
                                KotlinArg::Expr(kids.iter().find(|x| x.is_named()).copied()),
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Some((args, lambdas))
}
/// A parameter type with `vararg `, a trailing `?` and `kotlin.` removed.
fn kotlin_bare_type(ty: &str) -> &str {
    let ty = ty.strip_prefix("vararg ").unwrap_or(ty);
    let ty = ty.strip_suffix('?').unwrap_or(ty);
    ty.strip_prefix("kotlin.").unwrap_or(ty)
}
/// `_kotlin_bind_args`: the parameter each argument lands on, or `None`
/// when the overload cannot take the call. Positional arguments fill the
/// free parameters in order (a `vararg` takes the rest), named ones go to
/// their parameter and a trailing lambda to the last; every parameter
/// without a default must get an argument.
fn kotlin_bind_args(
    args: &[(Option<String>, KotlinArg<'_>)],
    lambdas: usize,
    params: &KotlinParams,
) -> Option<Vec<usize>> {
    let n = params.types.len();
    let vararg = params.types.iter().position(|t| t.starts_with("vararg "));
    let mut bound = vec![false; n];
    let mut out = vec![];
    let mut pos = 0;
    for (name, _) in args {
        if name.is_none() {
            // A named argument in its own position lets positional ones
            // follow it.
            while pos < n && bound[pos] && Some(pos) != vararg {
                pos += 1;
            }
        }
        let i = if let Some(name) = name {
            let i = params.names.iter().position(|p| p == name)?;
            if bound[i] {
                return None;
            }
            i
        } else if let Some(v) = vararg.filter(|v| pos >= *v) {
            v
        } else if pos < n {
            pos += 1;
            pos - 1
        } else {
            return None;
        };
        bound[i] = true;
        out.push(i);
    }
    if lambdas > 0 {
        if lambdas > 1 || n == 0 || (bound[n - 1] && Some(n - 1) != vararg) {
            return None;
        }
        // A lambda cannot be an Int or a String; other types may be
        // function types.
        if KOTLIN_LITERAL_TYPES.contains(&kotlin_bare_type(&params.types[n - 1])) {
            return None;
        }
        bound[n - 1] = true;
    }
    if params
        .required
        .iter()
        .zip(&bound)
        .any(|(required, bound)| *required && !bound)
    {
        return None;
    }
    Some(out)
}
/// `_kotlin_named_args`: the names of a Kotlin call's named arguments.
pub fn kotlin_named_args(call: Node<'_>, source: &[u8]) -> Vec<String> {
    let Some(args) = first_child(call, &["value_arguments"]) else {
        return vec![];
    };
    children(args)
        .into_iter()
        .filter(|a| a.kind_name() == "value_argument")
        .filter_map(|a| {
            let kids = children(a);
            (kids.len() >= 3
                && kids[1].kind_name() == "="
                && matches!(kids[0].kind_name(), "identifier" | "simple_identifier"))
            .then(|| read_text(kids[0], source).trim().to_string())
        })
        .collect()
}
/// `_kotlin_int_value`: the value of a Kotlin integer literal (`1_000`,
/// `0x7F`, `0b101`, `2L`); one past the i128 range saturates.
fn kotlin_int_value(text: &str) -> Option<i128> {
    let t = text
        .replace(['_', ' '], "")
        .trim_end_matches(['l', 'L'])
        .to_lowercase();
    let negative = t.starts_with('-');
    let t = t.trim_start_matches(['+', '-']);
    let (digits, radix) = if let Some(hex) = t.strip_prefix("0x") {
        (hex, 16)
    } else if let Some(bin) = t.strip_prefix("0b") {
        (bin, 2)
    } else {
        (t, 10)
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    let value = i128::from_str_radix(digits, radix).unwrap_or(i128::MAX);
    Some(if negative { -value } else { value })
}
/// `_kotlin_literal_type`: the type of a literal argument (`"s"`, `1`,
/// `-2L`, `true`), else `None`.
fn kotlin_literal_type(arg: Node<'_>, source: &[u8]) -> Option<&'static str> {
    let kind = arg.kind_name();
    let text = read_text(arg, source);
    let text = text.trim();
    let kids = children(arg);
    if kind == "unary_expression" && kids.len() == 2 && matches!(kids[0].kind_name(), "-" | "+") {
        // `-1000`: a signed number literal has the type of the number.
        let operand = kids[1];
        if !matches!(operand.kind_name(), "number_literal" | "float_literal") {
            return None;
        }
        let at = kotlin_literal_type(operand, source);
        let value = if at == Some("Int") {
            kotlin_int_value(text)
        } else {
            None
        };
        if value.is_some_and(|v| v < kotlin_int_range("Int").unwrap().0) {
            return Some("Long");
        }
        return at;
    }
    match kind {
        "string_literal" | "multiline_string_literal" => Some("String"),
        "character_literal" => Some("Char"),
        "number_literal" => {
            if text.trim_end_matches(['l', 'L']).ends_with(['u', 'U']) {
                return None; // unsigned
            }
            if text.ends_with(['L', 'l']) {
                return Some("Long");
            }
            // A literal past Int's range is a Long literal even without `L`.
            if kotlin_int_value(text).is_some_and(|v| v > kotlin_int_range("Int").unwrap().1) {
                return Some("Long");
            }
            Some("Int")
        }
        "float_literal" => Some(if text.ends_with(['f', 'F']) {
            "Float"
        } else {
            "Double"
        }),
        "boolean_literal" => Some("Boolean"),
        "identifier" if matches!(text, "true" | "false") => Some("Boolean"),
        _ => None,
    }
}
/// A Kotlin overload as the engine keeps it: `(signature, id, metadata)`.
pub type KotlinOverload = (String, String, Value);
/// `_kotlin_applicable` (Graphify 0.9.132, #6118): the overloads whose
/// parameters can take the call's arguments; empty when the call cannot be
/// read or none fit.
pub fn kotlin_applicable(
    overloads: &[KotlinOverload],
    call: Node<'_>,
    source: &[u8],
    params: &BTreeMap<String, KotlinParams>,
) -> Vec<KotlinOverload> {
    let Some((args, lambdas)) = kotlin_call_args(call, source) else {
        return vec![];
    };
    overloads
        .iter()
        .filter(|(_, id, _)| {
            params
                .get(id)
                .is_some_and(|p| kotlin_bind_args(&args, lambdas, p).is_some())
        })
        .cloned()
        .collect()
}
/// `_kotlin_pick_by_literals` (Graphify 0.9.132, #6118): the one overload
/// the call's literal arguments fit. Same-arity overloads (`show(Int)` /
/// `show(String)`) differ only by type; a literal's type is known, which
/// rules out a different basic parameter type. A named argument is checked
/// against the parameter it names; anything else is not judged.
pub fn kotlin_pick_by_literals(
    overloads: &[KotlinOverload],
    call: Node<'_>,
    source: &[u8],
    params: &BTreeMap<String, KotlinParams>,
) -> Option<String> {
    let (args, lambdas) = kotlin_call_args(call, source)?;
    let mut arg_types = vec![];
    let mut arg_values = vec![];
    for (_, arg) in &args {
        let at = match arg {
            KotlinArg::Expr(Some(expr)) => kotlin_literal_type(*expr, source),
            _ => None,
        };
        arg_types.push(at);
        arg_values.push(match arg {
            KotlinArg::Expr(Some(expr)) if at == Some("Int") => {
                kotlin_int_value(read_text(*expr, source).trim())
            }
            _ => None,
        });
    }
    if arg_types.iter().all(Option::is_none) && args.iter().all(|(name, _)| name.is_none()) {
        return None;
    }
    let fit = |id: &str, exact: bool| -> bool {
        let Some(info) = params.get(id) else {
            return false;
        };
        let Some(slots) = kotlin_bind_args(&args, lambdas, info) else {
            return false;
        };
        for (i, at) in arg_types.iter().enumerate() {
            let Some(at) = at else { continue };
            let pt = kotlin_bare_type(&info.types[slots[i]]);
            if !KOTLIN_LITERAL_TYPES.contains(&pt) {
                continue; // Any, generics, own types: not judged
            }
            let mismatch = if exact {
                pt != *at
            } else {
                !kotlin_literal_fits(at).contains(&pt)
            };
            if mismatch {
                return false;
            }
            // `pick(1000)` cannot mean pick(Byte): the value has to fit.
            if let Some((low, high)) = kotlin_int_range(pt)
                && let Some(value) = arg_values[i]
                && !(low <= value && value <= high)
            {
                return false;
            }
        }
        true
    };
    let mut fits = overloads
        .iter()
        .filter(|(_, id, _)| fit(id, false))
        .collect::<Vec<_>>();
    if fits.len() > 1 {
        fits.retain(|(_, id, _)| fit(id, true));
    }
    (fits.len() == 1).then(|| fits[0].1.clone())
}
/// One PHP closure's context (Graphify 0.9.132, #6084): the callable it is
/// declared in, whether it has no `$this` (it or that callable is
/// `static`, or that callable is a plain function), whether it sits in a
/// trait, how it is rebound before it runs, and its first and last line.
#[derive(Clone, Debug, PartialEq)]
pub struct PhpClosureScope {
    pub parent: String,
    pub no_this: bool,
    pub in_trait: bool,
    pub rebound: Option<&'static str>,
    pub lines: [usize; 2],
}
/// The per-file memo of [`php_closure_rebinding`]: each body's variables,
/// and whether a nested closure shares an outer variable.
#[derive(Default)]
pub struct PhpRebindCache<'t> {
    vars: std::collections::HashMap<usize, Rc<PhpVariableIndex<'t>>>,
    shares: std::collections::HashMap<(usize, String), bool>,
}
type PhpVariableIndex<'t> = BTreeMap<String, Vec<(Node<'t>, Vec<Node<'t>>)>>;
use std::rc::Rc;
/// `_PHP_CLASS_LIKE_TYPES` (Graphify 0.9.132, #6084).
const PHP_CLASS_LIKE_TYPES: [&str; 5] = [
    "class_declaration",
    "anonymous_class",
    "trait_declaration",
    "interface_declaration",
    "enum_declaration",
];
/// `_PHP_CLOSURE_INSPECTORS`: calls that are handed a closure but only look
/// at it, never run it (the language constructs among them).
const PHP_CLOSURE_INSPECTORS: [&str; 19] = [
    "array",
    "die",
    "empty",
    "eval",
    "exit",
    "isset",
    "list",
    "unset",
    "get_class",
    "gettype",
    "get_debug_type",
    "is_callable",
    "is_null",
    "is_object",
    "print_r",
    "spl_object_hash",
    "spl_object_id",
    "var_dump",
    "var_export",
];
/// `_php_unwrap`: `(node, parent)` with the parentheses around `node`
/// climbed out of.
fn php_unwrap(node: Node<'_>) -> (Node<'_>, Option<Node<'_>>) {
    let mut child = node;
    let mut parent = node.parent();
    while let Some(p) = parent.filter(|p| p.kind_name() == "parenthesized_expression") {
        child = p;
        parent = p.parent();
    }
    (child, parent)
}
/// `_php_closure_class_names`: the lowercased names that mean PHP's
/// `\Closure` where `node` sits: `\closure` always; bare `closure` in the
/// global namespace or once `use Closure;` imports it; every alias of
/// `use Closure as C;`. Only the namespace `node` is in counts.
fn php_closure_class_names(node: Node<'_>, src: &[u8]) -> BTreeSet<String> {
    let mut block = node.parent();
    while let Some(b) = block {
        if b.kind_name() == "namespace_definition" && b.child_by_field_name("body").is_some() {
            break;
        }
        block = b.parent();
    }
    let (namespaced, statements) = if let Some(b) = block {
        (
            b.child_by_field_name("name").is_some(),
            b.child_by_field_name("body").map(named).unwrap_or_default(),
        )
    } else {
        let mut root = node;
        while let Some(p) = root.parent() {
            root = p;
        }
        let mut current: Option<Node<'_>> = None;
        let mut statements = vec![];
        let mut found = false;
        for statement in named(root) {
            if statement.kind_name() == "namespace_definition"
                && statement.child_by_field_name("body").is_none()
            {
                if found {
                    break;
                }
                current = Some(statement);
                statements.clear();
                continue;
            }
            found = found
                || (statement.start_byte() <= node.start_byte()
                    && node.start_byte() < statement.end_byte());
            statements.push(statement);
        }
        (
            current.is_some_and(|c| c.child_by_field_name("name").is_some()),
            statements,
        )
    };
    let mut names = BTreeSet::from(["\\closure".to_string()]);
    if !namespaced {
        names.insert("closure".to_string());
    }
    for statement in statements
        .into_iter()
        .filter(|s| s.kind_name() == "namespace_use_declaration")
    {
        // `use function`/`use const` import no class.
        for clause in named(statement) {
            if clause.kind_name() != "namespace_use_clause"
                || children(clause)
                    .iter()
                    .any(|c| matches!(c.kind_name(), "function" | "const"))
            {
                continue;
            }
            let parts = named(clause)
                .into_iter()
                .filter(|c| matches!(c.kind_name(), "name" | "qualified_name"))
                .collect::<Vec<_>>();
            if parts.first().is_some_and(|p| {
                read_text(*p, src).trim_start_matches('\\').to_lowercase() == "closure"
            }) {
                names.insert(if parts.len() == 2 {
                    read_text(parts[1], src).to_lowercase()
                } else {
                    "closure".to_string()
                });
            }
        }
    }
    names
}
/// `_php_closure_use`: what one use of a closure value (the closure, or a
/// variable holding it) does with it: `this`/`scope` rebinds it, `copy` a
/// rebound copy nobody keeps, `runs` runs or hands on the closure itself,
/// `inspect` only looks at it, `assign` the right side of a plain `$v =
/// ...`, `reassign` the variable a plain `$v = ...` replaces, `unknown`
/// anything else.
fn php_closure_use(value: Node<'_>, src: &[u8]) -> &'static str {
    let (child, parent) = php_unwrap(value);
    let Some(parent) = parent else {
        return "unknown";
    };
    fn arguments_of(call: Node<'_>) -> Vec<Node<'_>> {
        call.child_by_field_name("arguments")
            .map(|args| {
                named(args)
                    .into_iter()
                    .filter(|c| matches!(c.kind_name(), "argument" | "variadic_placeholder"))
                    .collect()
            })
            .unwrap_or_default()
    }
    // Only positional arguments can be matched up: not named, not spread.
    let plain = |args: &[Node<'_>]| {
        args.iter().all(|a| {
            a.kind_name() == "argument"
                && a.child_by_field_name("name").is_none()
                && !named(*a)
                    .iter()
                    .any(|c| c.kind_name() == "variadic_unpacking")
        })
    };
    // The scope argument at `position` keeps the closure's class: left out,
    // 'static', `self::class`, `__CLASS__` or the enclosing class's own
    // `Name::class`.
    let keeps_class = |call: Node<'_>, args: &[Node<'_>], position: usize| -> bool {
        let Some(arg) = args.get(position) else {
            return true;
        };
        let value = named(*arg);
        let [node] = value[..] else {
            return false;
        };
        let text = read_text(node, src);
        match node.kind_name() {
            "string" | "encapsed_string" => {
                // `get`: a malformed string may end inside a character.
                return text.len() >= 2 && text.get(1..text.len() - 1) == Some("static");
            }
            "name" => return text.to_lowercase() == "__class__",
            "class_constant_access_expression" if text.to_lowercase().ends_with("::class") => {}
            _ => return false,
        }
        let named_class = text[..text.len() - "::class".len()].trim().to_lowercase();
        if named_class == "self" {
            return true;
        }
        let mut owner = call.parent();
        while let Some(o) = owner {
            if PHP_CLASS_LIKE_TYPES.contains(&o.kind_name()) {
                break;
            }
            owner = o.parent();
        }
        owner
            .and_then(|o| o.child_by_field_name("name"))
            .is_some_and(|n| named_class == read_text(n, src).to_lowercase())
    };
    // `bindTo()` and `bind()` return a rebound copy: one nobody keeps never
    // runs.
    let discarded = |call: Node<'_>| {
        php_unwrap(call)
            .1
            .is_some_and(|s| s.kind_name() == "expression_statement")
    };
    match parent.kind_name() {
        "member_call_expression" | "nullsafe_member_call_expression" => {
            let receiver = parent.child_by_field_name("object");
            if receiver.is_some_and(|r| r.id() == child.id())
                && let Some(name_node) = parent.child_by_field_name("name")
            {
                let args = arguments_of(parent);
                match read_text(name_node, src).to_lowercase().as_str() {
                    "call" => return "scope",
                    "__invoke" => return "runs",
                    "bindto" => {
                        if !plain(&args) {
                            return "scope";
                        }
                        if discarded(parent) {
                            return "copy";
                        }
                        return if keeps_class(parent, &args, 1) {
                            "this"
                        } else {
                            "scope"
                        };
                    }
                    _ => {}
                }
            }
            "unknown"
        }
        "function_call_expression"
            if parent
                .child_by_field_name("function")
                .is_some_and(|f| f.id() == child.id()) =>
        {
            // `$fn(...)` makes a new closure from it rather than run it.
            if arguments_of(parent)
                .iter()
                .any(|a| a.kind_name() == "variadic_placeholder")
            {
                "unknown"
            } else {
                "runs"
            }
        }
        "argument"
            if parent
                .parent()
                .is_some_and(|p| p.kind_name() == "arguments") =>
        {
            let Some(call) = parent.parent().and_then(|p| p.parent()).filter(|c| {
                matches!(
                    c.kind_name(),
                    "function_call_expression"
                        | "member_call_expression"
                        | "nullsafe_member_call_expression"
                        | "scoped_call_expression"
                )
            }) else {
                return "unknown";
            };
            let name = call
                .child_by_field_name(if call.kind_name() == "function_call_expression" {
                    "function"
                } else {
                    "name"
                })
                .map(|n| read_text(n, src).trim_start_matches('\\').to_lowercase())
                .unwrap_or_default();
            if name == "macro" {
                // Laravel's `Macroable::macro` binds the closure to the
                // macro's class; every call named `macro` counts.
                return "scope";
            }
            let scope = (call.kind_name() == "scoped_call_expression")
                .then(|| call.child_by_field_name("scope"))
                .flatten();
            if let Some(scope) = scope
                && php_closure_class_names(call, src)
                    .contains(&read_text(scope, src).to_lowercase())
            {
                let args = arguments_of(call);
                if name != "bind"
                    || !plain(&args)
                    || args.first().map(|a| a.id()) != Some(parent.id())
                {
                    return "unknown";
                }
                if discarded(call) {
                    return "copy";
                }
                return if keeps_class(call, &args, 2) {
                    "this"
                } else {
                    "scope"
                };
            }
            if PHP_CLOSURE_INSPECTORS.contains(&name.as_str()) {
                "inspect"
            } else {
                "runs"
            }
        }
        "return_statement" | "yield_expression" => "runs",
        "arrow_function"
            if parent
                .child_by_field_name("body")
                .is_some_and(|b| b.id() == child.id()) =>
        {
            "runs"
        }
        "expression_statement" | "anonymous_function_use_clause" | "simple_parameter" => "inspect",
        "unary_op_expression" => "inspect",
        "binary_expression" => {
            let op = parent
                .child_by_field_name("operator")
                .map(|o| read_text(o, src).to_lowercase())
                .unwrap_or_default();
            if matches!(
                op.as_str(),
                "===" | "!==" | "==" | "!=" | "<>" | "instanceof"
            ) {
                "inspect"
            } else {
                "unknown"
            }
        }
        "assignment_expression" => {
            let left = parent.child_by_field_name("left");
            let right = parent.child_by_field_name("right");
            if left.is_some_and(|l| l.id() == child.id()) {
                return if child.kind_name() == "variable_name" {
                    "reassign"
                } else {
                    "unknown"
                };
            }
            if right.is_some_and(|r| r.id() == child.id())
                && let Some(left) = left
            {
                if left.kind_name() == "variable_name" {
                    return if php_unwrap(parent)
                        .1
                        .is_some_and(|s| s.kind_name() == "expression_statement")
                    {
                        "assign"
                    } else {
                        "unknown"
                    };
                }
                if matches!(
                    left.kind_name(),
                    "member_access_expression"
                        | "nullsafe_member_access_expression"
                        | "scoped_property_access_expression"
                ) {
                    // Stored in a property: followed no further.
                    return "runs";
                }
            }
            "unknown"
        }
        _ => "unknown",
    }
}
/// `_php_variable_index`: every `$name` in `body` (a callable or the file),
/// by name, with the nested closures it sits in; nested functions and
/// classes are left out. Built once per body.
fn php_variable_index<'t>(
    body: Node<'t>,
    src: &[u8],
    cache: &mut PhpRebindCache<'t>,
) -> Rc<PhpVariableIndex<'t>> {
    if let Some(index) = cache.vars.get(&body.id()) {
        return index.clone();
    }
    let mut index: PhpVariableIndex<'t> = BTreeMap::new();
    // The closure chain is shared by every node under one closure: a new
    // copy is made only on entering a nested closure.
    let mut pending: Vec<(Node<'t>, Rc<Vec<Node<'t>>>)> = vec![(body, Rc::new(vec![]))];
    while let Some((node, mut chain)) = pending.pop() {
        if node.id() != body.id() {
            if matches!(node.kind_name(), "anonymous_function" | "arrow_function") {
                let mut longer = (*chain).clone();
                longer.push(node);
                chain = Rc::new(longer);
            } else if matches!(
                node.kind_name(),
                "method_declaration" | "function_definition"
            ) || PHP_CLASS_LIKE_TYPES.contains(&node.kind_name())
            {
                continue;
            }
        }
        if node.kind_name() == "variable_name" {
            index
                .entry(read_text(node, src))
                .or_default()
                .push((node, (*chain).clone()));
        }
        let mut cursor = node.walk();
        let kids = node.children(&mut cursor).collect::<Vec<_>>();
        for c in kids {
            pending.push((c, chain.clone()));
        }
    }
    let index = Rc::new(index);
    cache.vars.insert(body.id(), index.clone());
    index
}
/// `_php_shares_variable`: whether a nested closure sees the outer
/// `variable`: not through a parameter of that name; an anonymous function
/// only through `use ($v)`; an arrow function captures it.
fn php_shares_variable(
    callable: Node<'_>,
    variable: &str,
    src: &[u8],
    cache: &mut PhpRebindCache<'_>,
) -> bool {
    let key = (callable.id(), variable.to_string());
    if let Some(&known) = cache.shares.get(&key) {
        return known;
    }
    let shadowed = callable
        .child_by_field_name("parameters")
        .map(named)
        .unwrap_or_default()
        .iter()
        .any(|p| {
            p.child_by_field_name("name")
                .is_some_and(|n| read_text(n, src) == variable)
        });
    let shares = if shadowed {
        false
    } else if callable.kind_name() == "arrow_function" {
        true
    } else {
        first_child(callable, &["anonymous_function_use_clause"]).is_some_and(|clause| {
            named(clause).iter().any(|c| {
                matches!(c.kind_name(), "variable_name" | "by_ref")
                    && read_text(*c, src).trim_start_matches('&').trim() == variable
            })
        })
    };
    cache.shares.insert(key, shares);
    shares
}
/// `_php_closure_rebinding` (Graphify 0.9.132, #6084): how a closure is
/// rebound before it runs. `this`: only its object changes, so `$this` and
/// `static::` are no longer the enclosing class's (`bindTo($obj)`,
/// `Closure::bind(fn, $obj)`). `scope`: its class may change too, or a use
/// cannot be followed: nothing is known (fail closed). A closure stored in a
/// plain local variable is followed through every use of that variable in
/// the same callable, nested closures sharing it included; the strongest
/// rebinding wins, but a copy-making rebinding beside a visible run of the
/// original, with the variable never assigned again, counts as none.
pub fn php_closure_rebinding<'t>(
    closure: Node<'t>,
    src: &[u8],
    cache: &mut PhpRebindCache<'t>,
) -> Option<&'static str> {
    let use_kind = php_closure_use(closure, src);
    match use_kind {
        "this" | "scope" => return Some(use_kind),
        "unknown" => return Some("scope"),
        "assign" => {}
        _ => return None,
    }
    let assignment = php_unwrap(closure).1;
    let Some(left) = assignment.and_then(|a| a.child_by_field_name("left")) else {
        return Some("scope");
    };
    let variable = read_text(left, src);
    let mut body = assignment.and_then(|a| a.parent());
    while let Some(b) = body {
        if PHP_CALLABLE_TYPES.contains(&b.kind_name()) || b.kind_name() == "program" {
            break;
        }
        body = b.parent();
    }
    let Some(body) = body else {
        return Some("scope");
    };
    if body.kind_name() == "anonymous_function"
        && first_child(body, &["anonymous_function_use_clause"]).is_some_and(|clause| {
            named(clause).iter().any(|c| {
                c.kind_name() == "by_ref"
                    && read_text(*c, src).trim_start_matches('&').trim() == variable
            })
        })
    {
        // Captured by reference from outside: set here, used there.
        return Some("scope");
    }
    let mut kind: Option<&'static str> = None;
    let (mut runs, mut reassigned) = (false, false);
    let index = php_variable_index(body, src, cache);
    for (occurrence, chain) in index.get(&variable).into_iter().flatten() {
        if occurrence.id() == left.id() {
            continue;
        }
        if !chain
            .iter()
            .all(|nested| php_shares_variable(*nested, &variable, src, cache))
        {
            continue;
        }
        match php_closure_use(*occurrence, src) {
            // Handed on, or copied to another variable, unseen.
            "unknown" | "assign" => return Some("scope"),
            "scope" => kind = Some("scope"),
            "this" if kind.is_none() => kind = Some("this"),
            "runs" => runs = true,
            "reassign" => reassigned = true,
            _ => {}
        }
    }
    if kind.is_some() && runs && !reassigned {
        return None;
    }
    kind
}
/// `_kotlin_callback_type` (Graphify 0.9.133, #6237): the function type of
/// the nearest parameter named like the bare callee, captured parameters
/// included; `None` when there is none or it is no function type.
fn kotlin_callback_type<'t>(call: Node<'t>, name: &str, source: &[u8]) -> Option<Node<'t>> {
    let mut scope = call.parent();
    while let Some(n) = scope {
        if matches!(
            n.kind_name(),
            "function_declaration" | "anonymous_function" | "secondary_constructor"
        ) {
            let params = first_child(n, &["function_value_parameters"]);
            for param in params.into_iter().flat_map(children) {
                if param.kind_name() == "parameter"
                    && super::engine_calls::kotlin_binding_name(param, source).as_deref()
                        == Some(name)
                {
                    return first_child(param, &["function_type"]);
                }
            }
        }
        scope = n.parent();
    }
    None
}
/// `_kotlin_alias_target`: `name` through this file's type aliases; `None`
/// for a cycle.
pub(crate) fn kotlin_alias_target<'a>(
    name: &'a str,
    aliases: &'a BTreeMap<String, String>,
) -> Option<&'a str> {
    let mut name = name;
    let mut seen = BTreeSet::new();
    while let Some(next) = aliases.get(name) {
        if !seen.insert(name) {
            return None;
        }
        name = next;
    }
    Some(name)
}
/// Whether a Kotlin argument is a lambda, through labels, annotations and
/// parentheses, but not through a call that invokes it.
fn kotlin_is_lambda(expr: Option<Node<'_>>) -> bool {
    let mut expr = expr;
    while let Some(e) = expr.filter(|e| {
        matches!(
            e.kind_name(),
            "parenthesized_expression" | "labeled_expression" | "annotated_expression"
        )
    }) {
        expr = named(e).into_iter().rev().find(|c| !c.is_extra());
    }
    expr.is_some_and(|e| e.kind_name() == "lambda_literal")
}
/// `_kotlin_callback_inputs` (Graphify 0.9.133, #6237): whether a parameter
/// of function type hides the class's method `name` at `call`. `None` rules
/// the callback out; otherwise the input types only a class of another file
/// can rule out, empty when the callback hides the method for certain.
pub(crate) fn kotlin_callback_inputs(
    call: Node<'_>,
    name: &str,
    source: &[u8],
    local_types: &BTreeMap<String, bool>,
    aliases: &BTreeMap<String, String>,
) -> Option<Vec<String>> {
    let callback = kotlin_callback_type(call, name, source)?;
    if children(callback).iter().any(|c| c.kind_name() == ".") {
        return None;
    }
    let slots = first_child(callback, &["function_type_parameters"])?;
    let (args, trailing) = kotlin_call_args(call, source)?;
    let inputs: Vec<Node<'_>> = named(slots).into_iter().filter(|c| !c.is_extra()).collect();
    if args.len() + trailing != inputs.len() {
        return None;
    }
    let input_type = |name: Option<String>, scope: Node<'_>| -> Option<String> {
        let name = name.filter(|name| {
            !name.is_empty() && !kotlin_type_parameters_in_scope(scope, source).contains(name)
        })?;
        if aliases.contains_key(&name) {
            return kotlin_alias_target(&name, aliases).map(str::to_string);
        }
        let short = name.strip_prefix("kotlin.").unwrap_or(&name);
        Some(if KOTLIN_LITERAL_TYPES.contains(&short) {
            short.to_string()
        } else {
            name
        })
    };
    let mut pending = vec![];
    for (index, slot) in inputs.into_iter().enumerate() {
        // A trailing lambda fills a slot after the parenthesized arguments.
        let arg = args.get(index);
        let expr = match arg {
            // Function values take positional arguments.
            Some((Some(_), _)) | Some((_, KotlinArg::Spread)) => return None,
            Some((None, KotlinArg::Expr(expr))) => *expr,
            None => None,
        };
        let expected = if slot.kind_name() == "parameter" {
            Some(super::engine_calls::kotlin_declared_type(
                slot, None, source,
            ))
        } else {
            super::engine_calls::kotlin_type_name(Some(slot), source)
        };
        let Some(expected) = input_type(expected, callback).filter(|t| !t.is_empty()) else {
            continue;
        };
        if arg.is_none() || kotlin_is_lambda(expr) {
            // A `fun interface` accepts a lambda by conversion.
            if local_types.get(&expected) == Some(&true) {
                continue;
            }
        } else if let Some(expr) = expr {
            if let Some(literal) = kotlin_literal_type(expr, source) {
                if kotlin_literal_fits(literal).contains(&expected.as_str()) {
                    continue;
                }
            } else if matches!(
                expr.kind_name(),
                "identifier" | "simple_identifier" | "type_identifier"
            ) {
                let bound = super::engine_calls::kotlin_binding_type(
                    call,
                    &read_text(expr, source),
                    source,
                    false,
                );
                let actual = input_type(bound, call);
                if actual.as_deref().is_none_or(|actual| {
                    !KOTLIN_LITERAL_TYPES.contains(&actual) || actual == expected
                }) {
                    continue;
                }
            } else {
                continue;
            }
        } else {
            continue;
        }
        if KOTLIN_LITERAL_TYPES.contains(&expected.as_str()) || local_types.contains_key(&expected)
        {
            return None;
        }
        // Only a known class rules this argument out: an alias or a
        // supertype such as CharSequence might accept it.
        pending.push(expected);
    }
    Some(pending)
}
/// The module path behind each name a Python module binds by an absolute
/// import, and the plain replacement (`Config = Local`, `Config =
/// models.Config`) a later assignment gives an imported name.
pub type PythonAnnotationBindings = (BTreeMap<String, String>, BTreeMap<String, String>);
/// `_python_annotation_bindings` (Graphify 0.9.133, #6176).
pub fn python_annotation_bindings(root: Node<'_>, source: &[u8]) -> PythonAnnotationBindings {
    let mut modules = BTreeMap::new();
    let mut replacements = BTreeMap::new();
    for node in named(root) {
        let node = if node.kind_name() == "decorated_definition" {
            match node.child_by_field_name("definition") {
                Some(definition) => definition,
                None => continue,
            }
        } else {
            node
        };
        match node.kind_name() {
            "class_definition" | "function_definition" => {
                if let Some(name) = node.child_by_field_name("name") {
                    let name = read_text(name, source);
                    modules.remove(&name);
                    replacements.remove(&name);
                }
            }
            kind @ ("import_statement" | "import_from_statement") => {
                let prefix = if kind == "import_from_statement" {
                    match super::resolution_facts::python_import_from_module(node, source) {
                        Some((0, module)) => format!("{module}."),
                        _ => continue,
                    }
                } else {
                    String::new()
                };
                for (imported, local) in
                    super::resolution_facts::python_imported_names(node, source)
                {
                    // An unaliased `import a.b` binds `a`, not `a.b`.
                    let module = if prefix.is_empty() && imported.starts_with(&format!("{local}."))
                    {
                        local.clone()
                    } else {
                        format!("{prefix}{imported}")
                    };
                    replacements.remove(&local);
                    modules.insert(local, module);
                }
            }
            "expression_statement" => {
                let Some(assignment) = named(node)
                    .into_iter()
                    .next()
                    .filter(|a| a.kind_name() == "assignment")
                else {
                    continue;
                };
                let (Some(left), Some(right)) = (
                    assignment
                        .child_by_field_name("left")
                        .filter(|l| l.kind_name() == "identifier"),
                    assignment.child_by_field_name("right"),
                ) else {
                    continue;
                };
                let name = read_text(left, source);
                replacements.remove(&name);
                if modules.contains_key(&name)
                    && matches!(right.kind_name(), "identifier" | "attribute")
                {
                    replacements.insert(name, read_text(right, source));
                }
            }
            _ => {}
        }
    }
    (modules, replacements)
}
