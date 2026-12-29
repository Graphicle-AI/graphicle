// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/zig.py
//! Complete translation of the pinned Graphify Zig tree-sitter extractor.
use super::base::{file_stem, make_id, read_text};
use crate::{fsutil, io_compat, path_syntax};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    path::Path,
    rc::Rc,
};
use tree_sitter::Node;

fn children(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    super::base::each_child(node)
}
const CONTAINER_TYPES: &[&str] = &[
    "struct_declaration",
    "enum_declaration",
    "union_declaration",
    "opaque_declaration",
];
/// Bindings followed one inside another to find a receiver's type; a longer
/// chain leaves the receiver unknown.
const MAX_TYPE_STEPS: usize = 400;
/// What a receiver names or holds. `Std` and `Foreign` both mean that no
/// method of this file can be the target; they differ in what a call on them
/// returns: std never hands back this file's types, another module may.
#[derive(Clone, PartialEq)]
enum Type {
    Local(Rc<str>),
    Std,
    Foreign,
}
/// A name's type when that is known outright, or the node that gives the
/// name its type or value.
#[derive(Clone)]
enum Binding<'tree> {
    Type(Rc<str>),
    Node(Option<Node<'tree>>),
}
/// The names a container declares. The file is one too: a Zig file is itself
/// a struct.
#[derive(Default)]
struct Scope<'tree> {
    parent: Option<Rc<str>>,
    decls: HashMap<String, Binding<'tree>>,
    fields: HashMap<String, Binding<'tree>>,
    methods: HashMap<String, String>,
    return_types: HashMap<String, Option<Node<'tree>>>,
}
/// Parameters, locals and `|captures|` of a function by name, each with the
/// bytes it is visible in.
type Locals<'tree> = HashMap<String, Vec<(std::ops::Range<usize>, Option<Node<'tree>>)>>;
/// The binding chain is longer than [`MAX_TYPE_STEPS`].
struct TooLong;
struct Extractor<'tree, 'source> {
    source: &'source [u8],
    path: String,
    stem: String,
    file_id: String,
    nodes: Vec<Value>,
    edges: Vec<Value>,
    seen: HashSet<String>,
    /// (id, declaration, scope) of each function with a body.
    bodies: Vec<(String, Node<'tree>, Rc<str>)>,
    scopes: HashMap<Rc<str>, Scope<'tree>>,
    /// Type of each receiver node looked at; `None` while it is looked up, so
    /// a binding that refers to itself stays unknown.
    resolved: HashMap<usize, Option<Type>>,
    /// First node of each label.
    labels: HashMap<String, String>,
    /// Method name -> its id, or `None` when several types declare it.
    sole_methods: HashMap<String, Option<String>>,
    call_pairs: HashSet<(String, String)>,
    raw_calls: Vec<Value>,
}
impl<'tree> Extractor<'tree, '_> {
    fn node(&mut self, id: &str, label: &str, line: usize) {
        if self.seen.insert(id.into()) {
            self.nodes.push(json!({"id":id,"label":label,"file_type":"code","source_file":self.path,"source_location":format!("L{line}")}));
        }
    }
    fn edge(&mut self, source: &str, target: &str, relation: &str, line: usize) {
        self.edges.push(json!({"source":source,"target":target,"relation":relation,"confidence":"EXTRACTED","source_file":self.path,"source_location":format!("L{line}"),"weight":1.0}));
    }
    fn scope(&mut self, id: &Rc<str>) -> &mut Scope<'tree> {
        self.scopes.entry(id.clone()).or_default()
    }
    /// Name and type annotation or value of a variable or parameter.
    fn binding(&self, node: Node<'tree>) -> Option<(String, Option<Node<'tree>>)> {
        let name = node.child_by_field_name("name").or_else(|| {
            (node.kind() == "variable_declaration")
                .then(|| children(node).find(|c| c.kind() == "identifier"))?
        })?;
        let value = node
            .child_by_field_name("type")
            .or_else(|| last_named(node))
            .filter(|value| *value != name);
        Some((read_text(name, self.source), value))
    }
    fn add_fields(&mut self, container: Node<'tree>, id: &Rc<str>) {
        for field in children(container).filter(|c| c.kind() == "container_field") {
            let Some(name) = field
                .child_by_field_name("name")
                .or_else(|| children(field).find(|c| c.kind() == "identifier"))
            else {
                continue;
            };
            let value = if container.kind() == "enum_declaration" {
                Binding::Type(id.clone())
            } else {
                match field.child_by_field_name("type") {
                    Some(typ) if !CONTAINER_TYPES.contains(&typ.kind()) => Binding::Node(Some(typ)),
                    _ => continue,
                }
            };
            let name = read_text(name, self.source);
            self.scope(id).fields.insert(name, value);
        }
    }
    /// Declares a named container and returns its id. Two types can each nest
    /// an `Inner`: a top-level type, else the first nested one, keeps the
    /// plain id and any other is qualified by its owner (#6315).
    fn add_container(&mut self, name: &str, container: Node<'tree>, scope: &Rc<str>) -> Rc<str> {
        let mut id: Rc<str> = make_id([self.stem.as_str(), name]).into();
        let parent = self
            .scope(&id)
            .parent
            .get_or_insert_with(|| scope.clone())
            .clone();
        if parent != *scope && **scope != *self.file_id {
            id = make_id([&**scope, name]).into();
            self.scope(&id).parent.get_or_insert_with(|| scope.clone());
        }
        self.scope(scope)
            .decls
            .insert(name.into(), Binding::Type(id.clone()));
        self.add_fields(container, &id);
        id
    }
    fn extract_import(&mut self, node: Node<'tree>) {
        for child in children(node) {
            if child.kind() == "builtin_function" {
                let mut builtin = None;
                let mut args = None;
                for part in children(child) {
                    match part.kind() {
                        "builtin_identifier" => builtin = Some(read_text(part, self.source)),
                        "arguments" => args = Some(part),
                        _ => (),
                    }
                }
                if matches!(builtin.as_deref(), Some("@import" | "@cImport"))
                    && let Some(args) = args
                {
                    for arg in children(args) {
                        if matches!(arg.kind(), "string_literal" | "string") {
                            let raw = read_text(arg, self.source);
                            let raw = raw.trim_matches('"');
                            let module = raw
                                .rsplit('/')
                                .next()
                                .unwrap_or("")
                                .split('.')
                                .next()
                                .unwrap_or("");
                            if !module.is_empty() {
                                let id = make_id([module]);
                                self.edge(
                                    &self.file_id.clone(),
                                    &id,
                                    "imports_from",
                                    node.start_position().row + 1,
                                );
                            }
                            return;
                        }
                    }
                }
            } else if child.kind() == "field_expression" {
                self.extract_import(child);
                return;
            }
        }
    }
    fn walk(&mut self, node: Node<'tree>, owner: Option<&Rc<str>>) {
        let owner = owner.filter(|s| !s.is_empty());
        let scope = owner
            .cloned()
            .unwrap_or_else(|| self.file_id.as_str().into());
        // Enum members (`red`, `north = 0`) are `container_field`s directly under the
        // enum_declaration. A tagged union (`union(enum) { circle: f64, point }`)
        // has the same shape and its fields are the discriminant cases (0.9.75);
        // a bare struct/union's typed data fields share it and stay untouched.
        if node.kind() == "container_field"
            && let Some(owner) = owner
            && node
                .parent()
                .is_some_and(|p| p.kind() == "enum_declaration" || is_tagged_union(p))
        {
            let name = node
                .child_by_field_name("name")
                .or_else(|| children(node).find(|c| c.kind() == "identifier"));
            if let Some(name) = name {
                let name = read_text(name, self.source);
                if !name.is_empty() {
                    let line = node.start_position().row + 1;
                    let id = make_id([&**owner, name.as_str()]);
                    self.node(&id, &name, line);
                    self.edge(owner, &id, "case_of", line);
                }
            }
            return;
        }
        if node.kind() == "function_declaration" {
            if let Some(name) = node.child_by_field_name("name") {
                let name = read_text(name, self.source);
                let line = node.start_position().row + 1;
                let id = if let Some(owner) = owner {
                    let id = make_id([&**owner, name.as_str()]);
                    self.node(&id, &format!(".{name}()"), line);
                    self.edge(owner, &id, "method", line);
                    id
                } else {
                    let id = make_id([self.stem.as_str(), name.as_str()]);
                    self.node(&id, &format!("{name}()"), line);
                    self.edge(&self.file_id.clone(), &id, "contains", line);
                    id
                };
                let names = self.scope(&scope);
                names.methods.insert(name.clone(), id.clone());
                names
                    .return_types
                    .insert(name, node.child_by_field_name("type"));
                if node.child_by_field_name("body").is_some() {
                    self.bodies.push((id, node, scope));
                }
            }
            return;
        }
        if node.kind() == "variable_declaration" {
            if let Some((name, value)) = self.binding(node) {
                let names = self.scope(&scope);
                names.decls.entry(name).or_insert(Binding::Node(value));
            }
            let mut name = None;
            let mut value = None;
            for child in children(node) {
                match child.kind() {
                    "identifier" => name = Some(child),
                    "struct_declaration"
                    | "enum_declaration"
                    | "union_declaration"
                    | "error_set_declaration"
                    | "builtin_function"
                    | "field_expression" => value = Some(child),
                    _ => (),
                }
            }
            if let Some(value) = value {
                if matches!(
                    value.kind(),
                    "struct_declaration" | "enum_declaration" | "union_declaration"
                ) {
                    if let Some(name) = name {
                        let name = read_text(name, self.source);
                        let line = node.start_position().row + 1;
                        let id = self.add_container(&name, value, &scope);
                        self.node(&id, &name, line);
                        self.edge(&self.file_id.clone(), &id, "contains", line);
                        for child in children(value) {
                            self.walk(child, Some(&id));
                        }
                    }
                    return;
                }
                if value.kind() == "error_set_declaration" {
                    // `const E = error{ A, B };` names an enumeration of error
                    // values: a node for the set plus a `case_of` edge per
                    // `identifier` member (0.9.75).
                    if let Some(name) = name {
                        let name = read_text(name, self.source);
                        let line = node.start_position().row + 1;
                        let id = make_id([self.stem.as_str(), name.as_str()]);
                        self.node(&id, &name, line);
                        self.edge(&self.file_id.clone(), &id, "contains", line);
                        for child in children(value).filter(|c| c.kind() == "identifier") {
                            let member = read_text(child, self.source);
                            if member.is_empty() {
                                continue;
                            }
                            let member_line = child.start_position().row + 1;
                            let member_id = make_id([id.as_str(), member.as_str()]);
                            self.node(&member_id, &member, member_line);
                            self.edge(&id, &member_id, "case_of", member_line);
                        }
                    }
                    return;
                }
                if matches!(value.kind(), "builtin_function" | "field_expression") {
                    self.extract_import(node);
                }
            }
            return;
        }
        for child in children(node) {
            self.walk(child, owner);
        }
    }
    /// The type `node` names or holds, or `None` when that is not known.
    fn type_of(
        &mut self,
        node: Option<Node<'tree>>,
        scope: &Rc<str>,
        local: &Locals<'tree>,
        steps: usize,
    ) -> Result<Option<Type>, TooLong> {
        let Some(node) = node else { return Ok(None) };
        match self.resolved.entry(node.id()) {
            Entry::Occupied(found) => return Ok(found.get().clone()),
            Entry::Vacant(entry) => entry.insert(None),
        };
        if steps >= MAX_TYPE_STEPS {
            return Err(TooLong);
        }
        let found = self.find_type(node, scope, local, steps + 1)?;
        self.resolved.insert(node.id(), found.clone());
        Ok(found)
    }
    fn bound_type(
        &mut self,
        binding: Option<Binding<'tree>>,
        scope: &Rc<str>,
        steps: usize,
    ) -> Result<Option<Type>, TooLong> {
        match binding {
            Some(Binding::Type(id)) => Ok(Some(Type::Local(id))),
            Some(Binding::Node(node)) => self.type_of(node, scope, &Locals::new(), steps),
            None => Ok(None),
        }
    }
    fn find_type(
        &mut self,
        node: Node<'tree>,
        scope: &Rc<str>,
        local: &Locals<'tree>,
        steps: usize,
    ) -> Result<Option<Type>, TooLong> {
        match node.kind() {
            "identifier" => {
                let name = read_text(node, self.source);
                // Sibling blocks may reuse a name: the innermost block wins.
                let mut innermost: Option<(usize, Option<Node<'tree>>)> = None;
                for (block, value) in local.get(&name).into_iter().flatten() {
                    super::base::in_time();
                    if block.contains(&node.start_byte())
                        && innermost.is_none_or(|(start, _)| block.start > start)
                    {
                        innermost = Some((block.start, *value));
                    }
                }
                if let Some((_, value)) = innermost {
                    return self.type_of(value, scope, local, steps);
                }
                let mut at = Some(scope.clone());
                // An id can equal its owner's; no chain is longer than the
                // number of scopes.
                for _ in 0..=self.scopes.len() {
                    let Some(names) = at.as_ref().and_then(|at| self.scopes.get(at)) else {
                        break;
                    };
                    if let Some(binding) = names.decls.get(&name).cloned() {
                        return self.bound_type(Some(binding), &at.unwrap(), steps);
                    }
                    at = names.parent.clone();
                }
                Ok(None)
            }
            "builtin_function" => {
                let text = read_text(node, self.source);
                Ok(if text.starts_with("@This") {
                    Some(Type::Local(scope.clone()))
                } else if text.starts_with("@cImport") {
                    Some(Type::Std)
                } else if text.starts_with("@import") {
                    let std = ["\"std\"", "\"builtin\"", "\"std.zig\"", "/std.zig\""];
                    Some(if std.iter().any(|m| text.contains(m)) {
                        Type::Std
                    } else {
                        Type::Foreign
                    })
                } else {
                    None
                })
            }
            // A type local to a function has no nodes in the graph.
            kind if CONTAINER_TYPES.contains(&kind) => Ok(Some(Type::Foreign)),
            "pointer_type"
            | "nullable_type"
            | "error_union_type"
            | "try_expression"
            | "parenthesized_expression"
            | "null_coercion_expression"
            | "dereference_expression" => {
                let inner = node.child_by_field_name("ok").or_else(|| last_named(node));
                self.type_of(inner, scope, local, steps)
            }
            "struct_initializer" | "catch_expression" => {
                self.type_of(first_named(node), scope, local, steps)
            }
            "binary_expression" if children(node).any(|c| c.kind() == "orelse") => {
                self.type_of(first_named(node), scope, local, steps)
            }
            "field_expression" => {
                let object = node.child_by_field_name("object");
                let owner = self.type_of(object, scope, local, steps)?;
                let Some(member) = node.child_by_field_name("member") else {
                    return Ok(None);
                };
                let member = read_text(member, self.source);
                match owner {
                    // `handle.parser`: a field of another module's value may
                    // hold this file's type. `other.sub` is just a longer path
                    // into that module.
                    Some(Type::Foreign) if !member.starts_with(char::is_uppercase) => {
                        let text = read_text(node, self.source);
                        let root = text.split('.').next().unwrap_or("");
                        Ok((!local.contains_key(root)).then_some(Type::Foreign))
                    }
                    Some(Type::Local(owner)) => {
                        let binding = self.scopes.get(&owner).and_then(|names| {
                            let decl = names.decls.get(&member);
                            decl.or_else(|| names.fields.get(&member)).cloned()
                        });
                        self.bound_type(binding, &owner, steps)
                    }
                    owner => Ok(owner),
                }
            }
            "call_expression" => {
                let Some(function) = node.child_by_field_name("function") else {
                    return Ok(None);
                };
                let (owner, name) = match function.kind() {
                    "identifier" => (
                        Some(Type::Local(self.file_id.as_str().into())),
                        Some(function),
                    ),
                    "field_expression" => (
                        self.type_of(function.child_by_field_name("object"), scope, local, steps)?,
                        function.child_by_field_name("member"),
                    ),
                    _ => return Ok(None),
                };
                match owner {
                    // `allocator.create(Parser)` or `std.ArrayList(Parser)` can
                    // hand this file's own type back, so a local type among
                    // the arguments leaves the result unknown.
                    Some(Type::Std) => Ok((!self
                        .mentions_local_type(node, function, scope, local, steps)?)
                    .then_some(Type::Std)),
                    Some(Type::Local(owner)) => {
                        let returned = name.and_then(|name| {
                            let name = read_text(name, self.source);
                            *self.scopes.get(&owner)?.return_types.get(&name)?
                        });
                        self.type_of(returned, &owner, &Locals::new(), steps)
                    }
                    _ => Ok(None),
                }
            }
            _ => Ok(None),
        }
    }
    fn mentions_local_type(
        &mut self,
        call: Node<'tree>,
        function: Node<'tree>,
        scope: &Rc<str>,
        local: &Locals<'tree>,
        steps: usize,
    ) -> Result<bool, TooLong> {
        let mut stack: Vec<_> = named(call).filter(|c| *c != function).collect();
        while let Some(node) = stack.pop() {
            if matches!(
                node.kind(),
                "identifier" | "builtin_function" | "field_expression"
            ) && matches!(
                self.type_of(Some(node), scope, local, steps)?,
                Some(Type::Local(_))
            ) {
                return Ok(true);
            }
            // `self.gpa` says nothing about the type of `self`.
            if node.kind() != "field_expression" {
                stack.extend(named(node));
            }
        }
        Ok(false)
    }
    fn local_bindings(&self, function: Node<'tree>) -> Locals<'tree> {
        let mut found = Locals::new();
        // Each node with its parent and the parent of that.
        let mut stack: Vec<_> = named(function).map(|n| (n, function, function)).collect();
        while let Some((node, parent, above)) = stack.pop() {
            match node.kind() {
                "function_declaration" => continue,
                kind @ ("parameter" | "variable_declaration") => {
                    if let Some((name, value)) = self.binding(node) {
                        let block = if kind == "parameter" { above } else { parent };
                        found
                            .entry(name)
                            .or_default()
                            .push((block.byte_range(), value));
                    }
                }
                "payload" => {
                    for name in named(node) {
                        found
                            .entry(read_text(name, self.source))
                            .or_default()
                            .push((parent.byte_range(), None));
                    }
                }
                _ => (),
            }
            stack.extend(named(node).map(|n| (n, node, parent)));
        }
        found
    }
    /// The method a dotted call reaches, and whether that is a guess.
    fn member_target(
        &mut self,
        function: Node<'tree>,
        callee: &str,
        above: [Node<'tree>; 2],
        scope: &Rc<str>,
        local: &Locals<'tree>,
    ) -> (Option<String>, bool) {
        let receiver = function.child_by_field_name("object").or_else(|| {
            // `var l: Lexer = try .init();`: the annotation names the receiver.
            let holder = if above[0].kind() == "try_expression" {
                above[1]
            } else {
                above[0]
            };
            (holder.kind() == "variable_declaration").then(|| holder.child_by_field_name("type"))?
        });
        match self.type_of(receiver, scope, local, 0).unwrap_or(None) {
            Some(Type::Local(owner)) => {
                let names = self.scopes.get(&owner);
                (names.and_then(|n| n.methods.get(callee)).cloned(), false)
            }
            Some(_) => (None, false),
            // Receiver unknown: only a name that a single type of the file
            // declares is bound, as a guess.
            None => (self.sole_methods.get(callee).cloned().flatten(), true),
        }
    }
    /// `above` is the parent of `node` and the parent of that.
    fn walk_calls(
        &mut self,
        node: Node<'tree>,
        above: [Node<'tree>; 2],
        caller: &str,
        scope: &Rc<str>,
        local: &Locals<'tree>,
    ) {
        if node.kind() == "function_declaration" {
            return;
        }
        if node.kind() == "call_expression"
            && let Some(function) = node.child_by_field_name("function")
        {
            let name = read_text(function, self.source);
            let callee = name.rsplit('.').next().unwrap_or("");
            let member = name.contains('.');
            // A dotted call names a method, never a free function, and a bare
            // call a free function, never a method (Graphify 0.9.96). A dotted
            // call must also reach a method of its own receiver: nearly every
            // Zig type has `init` and `deinit` (#6315).
            let (target, guess) = if !member {
                (self.labels.get(&format!("{callee}()")).cloned(), false)
            } else if function.kind() == "field_expression" {
                self.member_target(function, callee, above, scope, local)
            } else {
                (None, false)
            };
            let line = node.start_position().row + 1;
            if let Some(target) = target.filter(|id| !id.is_empty() && id != caller) {
                if self.call_pairs.insert((caller.into(), target.clone())) {
                    self.edge(caller, &target, "calls", line);
                    if guess && let Some(edge) = self.edges.last_mut() {
                        edge["confidence"] = json!("INFERRED");
                        edge["weight"] = json!(0.75);
                    }
                }
            } else if !callee.is_empty() {
                self.raw_calls.push(json!({"caller_nid":caller,"callee":callee,"is_member_call":member,"source_file":self.path,"source_location":format!("L{line}")}));
            }
        }
        for child in children(node) {
            self.walk_calls(child, [node, above[0]], caller, scope, local);
        }
    }
    fn index_names(&mut self) {
        for node in &self.nodes {
            if let (Some(label), Some(id)) = (node["label"].as_str(), node["id"].as_str()) {
                self.labels.entry(label.into()).or_insert_with(|| id.into());
            }
        }
        for (at, names) in &self.scopes {
            if **at == *self.file_id {
                continue;
            }
            for (name, id) in &names.methods {
                self.sole_methods
                    .entry(name.clone())
                    .and_modify(|sole| {
                        if sole.as_ref() != Some(id) {
                            *sole = None;
                        }
                    })
                    .or_insert_with(|| Some(id.clone()));
            }
        }
    }
}
fn named(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    children(node).filter(|c| c.is_named())
}
fn first_named(node: Node<'_>) -> Option<Node<'_>> {
    named(node).next()
}
fn last_named(node: Node<'_>) -> Option<Node<'_>> {
    named(node).last()
}
pub fn extract_zig(path: &Path) -> Value {
    let source = match super::base::read_source_bytes(path, true) {
        Ok(source) => source,
        Err(error) => {
            return json!({"nodes":[],"edges":[],"error":io_compat::read_error(&error,path)});
        }
    };
    let mut parser = tree_sitter::Parser::new();
    if let Err(error) = parser.set_language(&match crate::grammar!(
        "grammar-zig",
        "tree_sitter_zig",
        tree_sitter_zig::LANGUAGE
    ) {
        Ok(l) => l,
        Err(e) => return json!({"nodes":[],"edges":[],"error":e}),
    }) {
        return json!({"nodes":[],"edges":[],"error":error.to_string()});
    }
    let Some(tree) = crate::extractors::base::parse_within_depth(&mut parser, &source) else {
        return json!({"nodes":[],"edges":[],"error":"Zig parse cancelled"});
    };
    let path_text = fsutil::path_string(path);
    let id = make_id([path_text.as_str()]);
    let parts = path_syntax::posix_parts(&path_text);
    let name = path_syntax::posix_name(&parts);
    let mut extractor = Extractor {
        source: &source,
        path: path_text,
        stem: file_stem(path),
        file_id: id.clone(),
        nodes: vec![],
        edges: vec![],
        seen: HashSet::new(),
        bodies: vec![],
        scopes: HashMap::new(),
        resolved: HashMap::new(),
        labels: HashMap::new(),
        sole_methods: HashMap::new(),
        call_pairs: HashSet::new(),
        raw_calls: vec![],
    };
    extractor.node(&id, name, 1);
    let root = tree.root_node();
    let file: Rc<str> = id.as_str().into();
    extractor.add_fields(root, &file);
    // A top-level type keeps the plain id even when a nested one of the same
    // name is declared before it.
    for declaration in children(root).filter(|c| c.kind() == "variable_declaration") {
        if let Some((name, _)) = extractor.binding(declaration)
            && children(declaration).any(|c| CONTAINER_TYPES.contains(&c.kind()))
        {
            let id: Rc<str> = make_id([extractor.stem.as_str(), name.as_str()]).into();
            extractor.scope(&id).parent = Some(file.clone());
        }
    }
    extractor.walk(root, None);
    extractor.index_names();
    for (caller, function, scope) in std::mem::take(&mut extractor.bodies) {
        if let Some(body) = function.child_by_field_name("body") {
            let local = extractor.local_bindings(function);
            extractor.walk_calls(body, [function, function], &caller, &scope, &local);
        }
    }
    extractor.edges.retain(|e| {
        extractor.seen.contains(e["source"].as_str().unwrap_or(""))
            && (extractor.seen.contains(e["target"].as_str().unwrap_or(""))
                || e["relation"] == "imports_from")
    });
    json!({"nodes":extractor.nodes,"edges":extractor.edges,"raw_calls":extractor.raw_calls})
}

/// A tagged union (`union(enum)` / `union(Tag)`) carries its tag in
/// parentheses, so it has a `(` child; a bare `union { ... }` has none.
fn is_tagged_union(node: Node<'_>) -> bool {
    node.kind() == "union_declaration" && children(node).any(|c| c.kind() == "(")
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(feature = "grammar-zig")]
    fn grammar_matches_the_pinned_python_package() {
        let language: tree_sitter::Language = tree_sitter_zig::LANGUAGE.into();
        assert_eq!(language.node_kind_count(), 274);
        assert_eq!(language.parse_state_count(), 1852);
        assert_eq!(language.abi_version(), 14);
    }
}
