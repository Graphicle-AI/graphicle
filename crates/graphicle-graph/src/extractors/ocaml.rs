// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/ocaml.py
//! Complete translation of the OCaml implementation/interface extractor.
use super::base::{file_stem, make_id, read_text};
use crate::{fsutil, io_compat, path_syntax};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};
use tree_sitter::Node;
fn children(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    super::base::each_child(node)
}
/// The `object ... end` body of a class binding: an `object_expression` in an
/// implementation, a `class_body_type` in an interface. A parametric class
/// nests it deeper, so descendants are searched in upstream's stack order.
fn object_body(binding: Node<'_>) -> Option<Node<'_>> {
    let mut stack: Vec<Node<'_>> = children(binding).collect();
    while let Some(node) = stack.pop() {
        if matches!(node.kind(), "object_expression" | "class_body_type") {
            return Some(node);
        }
        stack.extend(children(node));
    }
    None
}
/// What a name bound to something without a node in this file stands for (a
/// parameter, a local, an alias of an external module): `_OUTSIDE`.
const OUTSIDE: &str = "";
/// Module aliases and includes followed one inside another before a name is
/// taken to be outside the file; the lookup recurses once per step.
const MAX_MODULE_STEPS: usize = 500;
/// OCaml's namespaces a name can be looked up in.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Space {
    Value,
    Module,
}
/// What a binding stands for: a node id (or [`OUTSIDE`]), or the module an
/// alias or functor application in a container denotes.
#[derive(Clone)]
enum Target<'t> {
    Id(String),
    Alias(Node<'t>, String),
}
/// A binding and the byte offsets it is visible from and until
/// (`usize::MAX` unless it is local to an expression).
struct Binding<'t> {
    from: usize,
    until: usize,
    target: Target<'t>,
}
/// An `open` or `include`, with the offsets its names are visible in.
struct Opened<'t> {
    from: usize,
    until: usize,
    module: Option<Node<'t>>,
    included: bool,
}
/// A call recorded in the walk and resolved after it, so that a forward
/// reference (`let rec ... and ...`) resolves.
struct Call<'t> {
    caller: String,
    callee: String,
    qualifier: Option<Node<'t>>,
    full: String,
    line: usize,
    container: String,
    at: usize,
}
type Key = (Space, String, String);
struct Extractor<'source, 't> {
    source: &'source [u8],
    path: String,
    stem: String,
    file: String,
    nodes: Vec<Value>,
    edges: Vec<Value>,
    seen: HashSet<String>,
    /// What each node id stands for: (container id, kind, name).
    owners: HashMap<String, (String, &'static str, String)>,
    declared: HashSet<String>,
    bindings: HashMap<Key, Vec<Binding<'t>>>,
    /// The container a module or class is declared in.
    parent: HashMap<String, String>,
    opened: HashMap<String, Vec<Opened<'t>>>,
    calls: Vec<Call<'t>>,
    resolved: HashMap<usize, String>,
    members: HashMap<Key, Option<String>>,
    steps: usize,
}
fn line_of(node: Node<'_>) -> usize {
    node.start_position().row + 1
}
/// The module expression a wrapper or functor application is built on.
fn module_operand(node: Node<'_>) -> Option<Node<'_>> {
    ["module", "functor", "body"]
        .iter()
        .find_map(|field| node.child_by_field_name(field))
        .or_else(|| {
            (node.kind() == "parenthesized_module_expression")
                .then(|| node.named_child(0))
                .flatten()
        })
}
/// `let` and `module` are in scope only after their definition, unless `rec`:
/// in `let map t = map t` the inner `map` is an earlier one.
fn visible_from(definition: Node<'_>) -> usize {
    if children(definition).any(|c| c.kind() == "rec") {
        definition.start_byte()
    } else {
        definition.end_byte()
    }
}
/// `let ... in e` ends with `e`; a structure item stays in scope.
fn visible_until(definition: Node<'_>) -> usize {
    definition
        .parent()
        .filter(|outer| outer.kind() == "let_expression")
        .map_or(usize::MAX, |outer| outer.end_byte())
}
impl<'t> Extractor<'_, 't> {
    fn node(&mut self, id: &str, label: &str, line: usize) {
        if self.seen.insert(id.into()) {
            self.nodes.push(json!({"id":id,"label":label,"file_type":"code","source_file":self.path,"source_location":format!("L{line}")}));
        }
    }
    fn edge(&mut self, source: &str, target: &str, relation: &str, line: usize, inferred: bool) {
        self.edges.push(json!({"source":source,"target":target,"relation":relation,"confidence":if inferred{"INFERRED"}else{"EXTRACTED"},"source_file":self.path,"source_location":format!("L{line}"),"weight":1.0}));
    }
    fn ref_stub(&mut self, name: &str) -> String {
        let id = make_id([name]);
        if self.seen.insert(id.clone()) {
            self.nodes.push(json!({"id":id,"label":name,"file_type":"code","source_file":"","source_location":"","origin_file":self.path}));
        }
        id
    }
    fn named_text(&self, node: Node<'_>, kind: &str) -> Option<String> {
        children(node)
            .find(|n| n.kind() == kind)
            .map(|n| read_text(n, self.source))
    }
    fn last_name(&self, node: Node<'_>) -> Option<String> {
        children(node)
            .filter(|n| matches!(n.kind(), "value_name" | "module_name" | "constructor_name"))
            .last()
            .map(|n| read_text(n, self.source))
    }
    /// Adds the node of a definition and links it to its container. The id
    /// carries the whole module path (Graphify 0.9.134, #6317): one built from
    /// the file and the bare name merged the `t` or `create` of every
    /// submodule. Types, values and modules are separate namespaces, and `f`
    /// may stand next to `f'`; a later one of those is salted apart.
    fn declare(
        &mut self,
        container: &str,
        name: &str,
        kind: &'static str,
        node: Node<'_>,
        relation: Option<&str>,
    ) -> String {
        let prefix = if container == self.file {
            self.stem.as_str()
        } else {
            container
        };
        let mut id = make_id([prefix, name]);
        let owner = (container.to_string(), kind, name.to_string());
        if *self
            .owners
            .entry(id.clone())
            .or_insert_with(|| owner.clone())
            != owner
        {
            // Not salted with the container: its id holds this machine's path.
            let salt = crate::ids::decl_salt(&format!("{kind} {name}"));
            id = make_id([id.as_str(), salt.as_str()]);
        }
        self.declared.insert(name.into());
        let line = line_of(node);
        self.node(&id, name, line);
        let relation = relation.unwrap_or(if container == self.file {
            "defines"
        } else {
            "contains"
        });
        self.edge(container, &id, relation, line, false);
        id
    }
    fn bind(
        &mut self,
        space: Space,
        container: &str,
        name: &str,
        (from, until): (usize, usize),
        target: Target<'t>,
    ) {
        self.bindings
            .entry((space, container.into(), name.into()))
            .or_default()
            .push(Binding {
                from,
                until,
                target,
            });
    }
    /// Binds the names in the pattern of a parameter, match case or local
    /// `let`. They get no node, but hide any definition of the same name.
    fn bind_locals(&mut self, node: Node<'t>, container: &str, visible: (usize, usize)) {
        let mut stack: Vec<Node<'t>> = node.child_by_field_name("pattern").into_iter().collect();
        while let Some(n) = stack.pop() {
            let (space, name) = match n.kind() {
                "value_name" | "value_pattern" => (Space::Value, Some(read_text(n, self.source))),
                // `{ f; _ }`
                "field_pattern" if n.child_by_field_name("pattern").is_none() => (
                    Space::Value,
                    n.named_child(0)
                        .and_then(|field| self.named_text(field, "field_name")),
                ),
                // `(module M : S)`
                "package_pattern" => (Space::Module, self.named_text(n, "module_name")),
                _ => (Space::Value, None),
            };
            if let Some(name) = name.filter(|s| !s.is_empty()) {
                let outside = Target::Id(OUTSIDE.into());
                self.bind(space, container, &name, visible, outside);
            }
            stack.extend(children(n).filter(|c| c.is_named()));
        }
    }
    fn emit_type(&mut self, binding: Node<'_>, container: &str) {
        let Some(name) = self
            .named_text(binding, "type_constructor")
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        let id = self.declare(container, &name, "type", binding, None);
        for variant in children(binding).filter(|n| n.kind() == "variant_declaration") {
            for constructor in children(variant).filter(|n| n.kind() == "constructor_declaration") {
                if let Some(cname) = self
                    .named_text(constructor, "constructor_name")
                    .filter(|s| !s.is_empty())
                {
                    self.declare(&id, &cname, "constructor", constructor, None);
                }
            }
        }
    }
    /// One `module_binding` of a module definition, visible at `visible`.
    fn module_binding(
        &mut self,
        binding: Node<'t>,
        container: &str,
        enclosing: &str,
        visible: (usize, usize),
    ) {
        let Some(name) = self
            .named_text(binding, "module_name")
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        let id = self.declare(container, &name, "module", binding, None);
        self.parent.insert(id.clone(), container.into());
        let mut body = binding.child_by_field_name("body");
        let mut params: Vec<Node<'t>> = children(binding).collect();
        while let Some(wrapper) = body.filter(|b| {
            matches!(
                b.kind(),
                "typed_module_expression" | "parenthesized_module_expression" | "functor"
            )
        }) {
            params.extend(children(wrapper));
            body = module_operand(wrapper);
        }
        let target = match body {
            Some(body) if matches!(body.kind(), "module_path" | "module_application") => {
                Target::Alias(body, container.into())
            }
            _ => Target::Id(id.clone()),
        };
        self.bind(Space::Module, container, &name, visible, target);
        for param in params {
            if param.kind() == "module_parameter"
                && let Some(name) = self
                    .named_text(param, "module_name")
                    .filter(|s| !s.is_empty())
            {
                let visible = (param.end_byte(), usize::MAX);
                let outside = Target::Id(OUTSIDE.into());
                self.bind(Space::Module, &id, &name, visible, outside);
            }
        }
        for child in children(binding) {
            self.walk(child, &id, enclosing);
        }
    }
    /// One `class_binding` of a class definition (#3838): the class, its
    /// `method` members and instance variables.
    fn class_binding(&mut self, binding: Node<'t>, container: &str) {
        let Some(class) = self
            .named_text(binding, "class_name")
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        let id = self.declare(container, &class, "class", binding, None);
        self.parent.insert(id.clone(), container.into());
        // `class c f = let g = ... in object ... end`
        let mut header = Some(binding);
        while let Some(part) = header {
            for child in children(part) {
                if child.kind() == "parameter" {
                    self.bind_locals(child, &id, (child.end_byte(), part.end_byte()));
                } else if child.kind() == "value_definition" {
                    let visible = (visible_from(child), part.end_byte());
                    for binding in children(child) {
                        self.bind_locals(binding, &id, visible);
                    }
                }
            }
            header = part.child_by_field_name("body");
        }
        let Some(body) = object_body(binding) else {
            return;
        };
        for member in children(body) {
            match member.kind() {
                "method_definition" | "method_specification" => {
                    let Some(method) = self
                        .named_text(member, "method_name")
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let method_id = self.declare(&id, &method, "method", member, Some("method"));
                    // Methods are only reachable as `obj#m`, so they are not
                    // bound as values.
                    for child in children(member) {
                        self.walk(child, &id, &method_id);
                    }
                }
                "instance_variable_definition" | "instance_variable_specification" => {
                    let Some(variable) = self
                        .named_text(member, "instance_variable_name")
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    self.declare(&id, &variable, "field", member, None);
                    let visible = (member.end_byte(), body.end_byte());
                    let outside = Target::Id(OUTSIDE.into());
                    self.bind(Space::Value, &id, &variable, visible, outside);
                }
                _ => (),
            }
        }
    }
    fn open(
        &mut self,
        container: &str,
        (from, until): (usize, usize),
        module: Option<Node<'t>>,
        included: bool,
    ) {
        self.opened
            .entry(container.into())
            .or_default()
            .push(Opened {
                from,
                until,
                module,
                included,
            });
    }
    fn walk(&mut self, node: Node<'t>, container: &str, enclosing: &str) {
        match node.kind() {
            "open_module" => {
                let module = children(node).find(|n| n.kind() == "module_path");
                if let Some(name) = module
                    .and_then(|n| self.last_name(n))
                    .filter(|s| !s.is_empty())
                {
                    let target = self.ref_stub(&name);
                    self.edge(container, &target, "imports_from", line_of(node), true);
                    let visible = (node.end_byte(), visible_until(node));
                    self.open(container, visible, module, false);
                }
                return;
            }
            // `M.(e)`, `M.[e]`, `M.{e}`
            "local_open_expression" => {
                let visible = (node.start_byte(), node.end_byte());
                self.open(container, visible, node.named_child(0), false);
            }
            "include_module" => {
                let module = node.child_by_field_name("module");
                self.open(container, (node.end_byte(), usize::MAX), module, true);
            }
            // `module A = ... and B = ...` nests every binding under the one
            // definition: each is walked, on its own line (Graphify 0.9.97).
            "module_definition" => {
                let visible = (visible_from(node), visible_until(node));
                for binding in children(node).filter(|n| n.kind() == "module_binding") {
                    self.module_binding(binding, container, enclosing, visible);
                }
                return;
            }
            "module_type_definition" => {
                if let Some(name) = self
                    .named_text(node, "module_type_name")
                    .filter(|s| !s.is_empty())
                {
                    let id = self.declare(container, &name, "module type", node, None);
                    self.parent.insert(id.clone(), container.into());
                    for child in children(node) {
                        self.walk(child, &id, enclosing);
                    }
                    return;
                }
            }
            "value_definition" => {
                // A local `let x = e in body` mints no node and keeps the
                // enclosing function as the caller.
                let top = node
                    .parent()
                    .is_some_and(|n| matches!(n.kind(), "compilation_unit" | "structure"));
                let visible = (visible_from(node), visible_until(node));
                for binding in children(node).filter(|n| n.kind() == "let_binding") {
                    let mut scope = enclosing.to_string();
                    if let Some(name) = self
                        .named_text(binding, "value_name")
                        .filter(|s| !s.is_empty() && top)
                    {
                        scope = self.declare(container, &name, "value", binding, None);
                        let target = Target::Id(scope.clone());
                        let visible = (visible.0, usize::MAX);
                        self.bind(Space::Value, container, &name, visible, target);
                    } else if visible.1 < usize::MAX {
                        self.bind_locals(binding, container, visible);
                    }
                    for child in children(binding) {
                        self.walk(child, container, &scope);
                    }
                }
                return;
            }
            "value_specification" => {
                if let Some(name) = self
                    .named_text(node, "value_name")
                    .filter(|s| !s.is_empty())
                {
                    let id = self.declare(container, &name, "value", node, None);
                    let visible = (node.end_byte(), usize::MAX);
                    self.bind(Space::Value, container, &name, visible, Target::Id(id));
                }
                return;
            }
            "type_definition" => {
                for binding in children(node).filter(|n| n.kind() == "type_binding") {
                    self.emit_type(binding, container);
                }
                return;
            }
            // #3838: `class c = object ... end` (.ml) and `class c : object ...
            // end` (.mli) define the class, its `method` members and instance
            // variables; every binding of `class a = ... and b = ...`, each on
            // its own line (Graphify 0.9.97).
            "class_definition" => {
                for binding in children(node).filter(|n| n.kind() == "class_binding") {
                    self.class_binding(binding, container);
                }
                return;
            }
            "parameter" => {
                if let Some(parent) = node.parent() {
                    self.bind_locals(node, container, (node.end_byte(), parent.end_byte()));
                }
            }
            "match_case" => {
                self.bind_locals(node, container, (node.start_byte(), node.end_byte()));
            }
            "application_expression" => {
                if let Some(function) = node.named_child(0).filter(|n| n.kind() == "value_path")
                    && let Some(callee) = self.last_name(function).filter(|s| !s.is_empty())
                {
                    self.calls.push(Call {
                        caller: if enclosing.is_empty() {
                            self.file.clone()
                        } else {
                            enclosing.into()
                        },
                        callee,
                        qualifier: children(function).find(|n| n.kind() == "module_path"),
                        full: read_text(function, self.source),
                        line: line_of(node),
                        container: container.into(),
                        at: function.start_byte(),
                    });
                }
            }
            _ => (),
        }
        for child in children(node) {
            self.walk(child, container, enclosing);
        }
    }
    /// The id of the module a module expression in `container` denotes, or
    /// [`OUTSIDE`]. For a functor application that is the functor, whose body
    /// defines the members.
    fn resolve_module(&mut self, node: Option<Node<'t>>, container: &str) -> String {
        let Some(node) = node else {
            return OUTSIDE.into();
        };
        if let Some(found) = self.resolved.get(&node.id()) {
            return found.clone();
        }
        if self.steps >= MAX_MODULE_STEPS {
            return OUTSIDE.into();
        }
        self.steps += 1;
        // A cyclic alias resolves to nothing.
        self.resolved.insert(node.id(), OUTSIDE.into());
        let found = if node.kind() != "module_path" {
            self.resolve_module(module_operand(node), container)
        } else {
            let name = self.last_name(node).unwrap_or_default();
            match children(node).find(|c| c.kind() == "module_path") {
                None => self
                    .lookup(Space::Module, container, &name, node.start_byte())
                    .unwrap_or_default(),
                Some(prefix) => {
                    let outer = self.resolve_module(Some(prefix), container);
                    if outer.is_empty() {
                        OUTSIDE.into()
                    } else {
                        self.member(Space::Module, &outer, &name)
                            .unwrap_or_default()
                    }
                }
            }
        };
        self.steps -= 1;
        self.resolved.insert(node.id(), found.clone());
        found
    }
    /// What `container.name` denotes, including what `container` includes.
    fn member(&mut self, space: Space, container: &str, name: &str) -> Option<String> {
        let key = (space, container.to_string(), name.to_string());
        if let Some(found) = self.members.get(&key) {
            return found.clone();
        }
        if self.steps >= MAX_MODULE_STEPS {
            return None;
        }
        self.steps += 1;
        self.members.insert(key.clone(), None); // modules that include each other
        let found = self.find(space, container, name, usize::MAX);
        self.steps -= 1;
        self.members.insert(key, found.clone());
        found
    }
    /// The latest binding of `name` in one container that is visible at offset
    /// `at` (`usize::MAX`: from outside): its own, one an `include` brings in,
    /// or one an `open` does, which ends before `usize::MAX` as it exports
    /// nothing. None if there is none, [`OUTSIDE`] if it is bound to something
    /// with no node here.
    fn find(&mut self, space: Space, container: &str, name: &str, at: usize) -> Option<String> {
        super::base::in_time();
        let own = self
            .bindings
            .get(&(space, container.to_string(), name.to_string()))
            .and_then(|all| all.iter().rfind(|b| b.from <= at && at <= b.until))
            .map(|b| (b.from, b.target.clone()));
        let count = self.opened.get(container).map_or(0, Vec::len);
        for i in (0..count).rev() {
            super::base::in_time();
            let open = &self.opened[container][i];
            if own.as_ref().is_some_and(|(from, _)| open.from <= *from) {
                break;
            }
            if open.from <= at && (open.included || at < open.until) {
                let module = open.module;
                let source = self.resolve_module(module, container);
                if !source.is_empty()
                    && let Some(found) = self.member(space, &source, name)
                {
                    return Some(found);
                }
            }
        }
        match own?.1 {
            Target::Id(id) => Some(id),
            Target::Alias(module, container) => Some(self.resolve_module(Some(module), &container)),
        }
    }
    fn lookup(&mut self, space: Space, container: &str, name: &str, at: usize) -> Option<String> {
        let mut scope = Some(container.to_string());
        while let Some(current) = scope {
            if let Some(found) = self.find(space, &current, name, at) {
                return Some(found);
            }
            scope = self.parent.get(&current).cloned();
        }
        None
    }
    fn resolve_calls(&mut self) {
        for call in std::mem::take(&mut self.calls) {
            let target = match call.qualifier {
                None => self.lookup(Space::Value, &call.container, &call.callee, call.at),
                Some(qualifier) => {
                    let module = self.resolve_module(Some(qualifier), &call.container);
                    if module.is_empty() {
                        None
                    } else {
                        self.member(Space::Value, &module, &call.callee)
                    }
                }
            };
            let (target, inferred) = match target {
                // A parameter or a local.
                Some(target) if target.is_empty() => continue,
                Some(target) => (target, false),
                // The cross-file rewire collapses a bare-name stub onto another
                // file's definition.
                None if !self.declared.contains(&call.callee) => {
                    (self.ref_stub(&call.callee), true)
                }
                // An external call such as `Reg_spec.create` in a file with its
                // own `create`: a bare-name stub would be rewired onto that one.
                None if call.qualifier.is_some() => (self.ref_stub(&call.full), true),
                // A name from an external `open`: the declaration this file
                // has under that name is not in scope here.
                None => continue,
            };
            self.edge(&call.caller, &target, "calls", call.line, inferred);
        }
    }
}
pub fn extract_ocaml(path: &Path) -> Value {
    let source = match super::base::read_source_bytes(path, true) {
        Ok(s) => s,
        Err(error) => {
            return json!({"nodes":[],"edges":[],"error":io_compat::read_error(&error,path)});
        }
    };
    let mut parser = tree_sitter::Parser::new();
    // The suffix after `.graphifyrc` language overrides (#2961).
    let language = if crate::extract_languages::effective_suffix(path) == ".mli" {
        crate::grammar!(
            "grammar-ocaml",
            "tree_sitter_ocaml_interface",
            tree_sitter_ocaml::LANGUAGE_OCAML_INTERFACE
        )
    } else {
        crate::grammar!(
            "grammar-ocaml",
            "tree_sitter_ocaml",
            tree_sitter_ocaml::LANGUAGE_OCAML
        )
    };
    let language = match language {
        Ok(language) => language,
        Err(error) => return json!({"nodes":[],"edges":[],"error":error}),
    };
    if let Err(error) = parser.set_language(&language) {
        return json!({"nodes":[],"edges":[],"error":error.to_string()});
    }
    // The scanner recurses once per comment opened in a comment.
    let comments = crate::extractors::base::scanner_depth("ocaml", &source);
    if comments > crate::extractors::base::MAX_SCANNER_DEPTH {
        crate::extractors::base::note_too_deep(None, comments);
        return json!({"nodes":[],"edges":[],"error":crate::extractors::base::TOO_DEEP_ERROR});
    }
    let Some(tree) = crate::extractors::base::parse_within_depth(&mut parser, &source) else {
        return json!({"nodes":[],"edges":[],"error":"OCaml parse cancelled"});
    };
    let text = fsutil::path_string(path);
    let parts = path_syntax::posix_parts(&text);
    let name = path_syntax::posix_name(&parts);
    let file = make_id([text.as_str()]);
    let mut ex = Extractor {
        source: &source,
        path: text,
        stem: file_stem(path),
        file: file.clone(),
        nodes: vec![],
        edges: vec![],
        seen: HashSet::new(),
        owners: HashMap::new(),
        declared: HashSet::new(),
        bindings: HashMap::new(),
        parent: HashMap::new(),
        opened: HashMap::new(),
        calls: vec![],
        resolved: HashMap::new(),
        members: HashMap::new(),
        steps: 0,
    };
    ex.node(&file, name, 1);
    ex.walk(tree.root_node(), &file, "");
    ex.resolve_calls();
    json!({"nodes":ex.nodes,"edges":ex.edges})
}
#[cfg(test)]
mod tests {
    #[test]
    #[cfg(feature = "grammar-ocaml")]
    fn grammar_matches_pinned_reference() {
        for (language, nodes, states) in [
            (tree_sitter_ocaml::LANGUAGE_OCAML, 470, 8356),
            (tree_sitter_ocaml::LANGUAGE_OCAML_INTERFACE, 469, 7337),
        ] {
            let l: tree_sitter::Language = language.into();
            assert_eq!(l.node_kind_count(), nodes);
            assert_eq!(l.parse_state_count(), states);
            assert_eq!(l.abi_version(), 15);
        }
    }
}
