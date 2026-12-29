// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/engine.py
//! Types of the names in scope at a Scala call (Graphify 0.9.134, #6338).
use super::{
    base::{each_child, in_time, read_text},
    engine::{MAX_ANCESTORS, next_bases},
    engine_types::{children, first_child, named},
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use tree_sitter::Node;

/// `_SCALA_OWNER_TYPES`.
pub(crate) const OWNERS: [&str; 5] = [
    "class_definition",
    "object_definition",
    "trait_definition",
    "enum_definition",
    "given_definition",
];
const BLOCKS: [&str; 4] = [
    "block",
    "indented_block",
    "case_clause",
    "lambda_expression",
];
const BODIES: [&str; 3] = ["template_body", "with_template_body", "enum_body"];
const VALUE_DEFINITIONS: [&str; 4] = [
    "val_definition",
    "var_definition",
    "val_declaration",
    "var_declaration",
];

/// What `receiver.m()` is called on: the caller's own instance (`this` or
/// `super`), or a value of a type (`""` when the source does not say).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Receiver {
    Own(&'static str),
    Type(String),
}

/// The names one scope declares.
#[derive(Default)]
struct Declared<'t> {
    /// The definition of each type, `None` when it is no class with a node.
    types: HashMap<String, Option<Node<'t>>>,
    /// The statement that declares each value.
    values: HashMap<String, Node<'t>>,
    /// The type of each name the scope itself binds: a parameter, or a name
    /// of a `case`, a `for` or a lambda.
    bound: HashMap<String, Option<Node<'t>>>,
}

/// `_ScalaScopes`: a type is the name of a class of this file, or "" when the
/// source does not say or the class has no node here. Lookups return `None`
/// when a scope does not declare the name at all, so the nearest declaration
/// decides: an untyped one hides a typed one further out. Each scope's
/// declarations are read once.
pub(crate) struct ScalaScopes<'t, 's> {
    source: &'s [u8],
    /// `Node::parent` descends from the root on every call.
    parents: HashMap<usize, Node<'t>>,
    scopes: HashMap<usize, Declared<'t>>,
    inherited: HashMap<(usize, String), Option<String>>,
}

impl<'t, 's> ScalaScopes<'t, 's> {
    /// The scopes of the tree `node` belongs to.
    pub(crate) fn new(node: Node<'t>, source: &'s [u8]) -> Self {
        let mut root = node;
        while let Some(parent) = root.parent() {
            root = parent;
        }
        let mut parents = HashMap::new();
        let mut stack = vec![root];
        while let Some(parent) = stack.pop() {
            for child in each_child(parent) {
                parents.insert(child.id(), parent);
                if child.child_count() > 0 {
                    stack.push(child);
                }
            }
        }
        Self {
            source,
            parents,
            scopes: HashMap::new(),
            inherited: HashMap::new(),
        }
    }
    fn text(&self, node: Option<Node<'_>>) -> String {
        node.map(|n| read_text(n, self.source)).unwrap_or_default()
    }
    fn name(&self, node: Node<'_>) -> String {
        self.text(node.child_by_field_name("name"))
    }
    fn parent(&self, node: Node<'_>) -> Option<Node<'t>> {
        self.parents.get(&node.id()).copied()
    }
    fn declared(&mut self, scope: Node<'t>) -> &Declared<'t> {
        if !self.scopes.contains_key(&scope.id()) {
            let read = self.read(scope);
            self.scopes.insert(scope.id(), read);
        }
        &self.scopes[&scope.id()]
    }
    fn read(&self, scope: Node<'t>) -> Declared<'t> {
        let mut out = Declared::default();
        let kind = scope.kind();
        match kind {
            "case_clause" => {
                if let Some(pattern) = scope.child_by_field_name("pattern") {
                    self.pattern(pattern, &mut out.bound);
                }
            }
            "lambda_expression" => {
                let mut cursor = scope.walk();
                let bare: Vec<Node<'t>> = scope
                    .children_by_field_name("parameters", &mut cursor)
                    .filter(Node::is_named)
                    .collect();
                if let Some(first) = bare.first().filter(|n| n.kind() == "identifier") {
                    out.bound
                        .insert(self.text(Some(*first)), bare.get(1).copied());
                }
            }
            _ => {}
        }
        for child in children(scope) {
            if kind == "for_expression" && child.kind() == "enumerators" {
                for enumerator in named(child) {
                    if let Some(pattern) = named(enumerator).into_iter().next() {
                        let mut names = HashMap::new();
                        self.pattern(pattern, &mut names);
                        for (name, ty) in names {
                            out.bound.entry(name).or_insert(ty);
                        }
                    }
                }
            }
            if !BODIES.contains(&kind)
                && matches!(child.kind(), "parameters" | "class_parameters" | "bindings")
            {
                for param in named(child) {
                    out.bound
                        .entry(self.name(param))
                        .or_insert_with(|| param.child_by_field_name("type"));
                }
            }
            if child.is_named() {
                self.declare(child, BLOCKS.contains(&kind), &mut out);
            }
        }
        out
    }
    /// Add the names `stmt` declares.
    fn declare(&self, stmt: Node<'t>, in_block: bool, out: &mut Declared<'t>) {
        match stmt.kind() {
            "type_parameters" => {
                for mut param in named(stmt) {
                    while let Some(inner) = param.named_child(0) {
                        param = inner;
                    }
                    out.types.insert(self.text(Some(param)), None);
                }
            }
            "class_definition" | "trait_definition" | "enum_definition" => {
                out.types
                    .entry(self.name(stmt))
                    .or_insert((!in_block).then_some(stmt));
            }
            "type_definition" => {
                out.types.entry(self.name(stmt)).or_insert(None);
            }
            "self_type" => {
                if let Some(first) = stmt.named_child(0) {
                    out.values.entry(self.text(Some(first))).or_insert(stmt);
                }
            }
            "object_definition"
            | "function_definition"
            | "function_declaration"
            | "given_definition" => {
                out.values.entry(self.name(stmt)).or_insert(stmt);
            }
            kind if VALUE_DEFINITIONS.contains(&kind) => {
                if let Some(pattern) = value_pattern(stmt) {
                    let mut names = HashMap::new();
                    self.pattern(pattern, &mut names);
                    for name in names.into_keys() {
                        out.values.entry(name).or_insert(stmt);
                    }
                }
            }
            _ => {}
        }
    }
    /// Names a pattern binds, each with its type node when it has one.
    fn pattern(&self, pattern: Node<'t>, names: &mut HashMap<String, Option<Node<'t>>>) {
        if pattern.kind() == "identifier" {
            names.insert(self.text(Some(pattern)), None);
            return;
        }
        for child in named(pattern) {
            self.pattern(child, names);
        }
        if pattern.kind() == "typed_pattern" {
            names.insert(
                self.text(pattern.child_by_field_name("pattern")),
                pattern.child_by_field_name("type"),
            );
        }
    }
    /// The class a type names. A `Service` nested in some other object is not
    /// the `Service` a file imports, and a qualified `java.util.Random` often
    /// sits inside a class called `Random` that is not the type meant.
    fn type_name(&mut self, node: Option<Node<'t>>) -> String {
        let mut node = node;
        while let Some(n) =
            node.filter(|n| matches!(n.kind(), "generic_type" | "lazy_parameter_type"))
        {
            node = n.child_by_field_name("type").or_else(|| n.named_child(0));
        }
        match node {
            Some(n) if self.class(n).is_some() => self.text(Some(n)),
            _ => String::new(),
        }
    }
    /// Definition of the class a type identifier names.
    fn class(&mut self, node: Node<'t>) -> Option<Node<'t>> {
        if node.kind() != "type_identifier" {
            return None;
        }
        let name = self.text(Some(node));
        let mut scope = self.parent(node);
        while let Some(s) = scope {
            in_time();
            if let Some(found) = self.declared(s).types.get(&name) {
                return *found;
            }
            scope = self.parent(s);
        }
        None
    }
    /// Type of the field `name` a class, or `new Repo { ... }`, gets from a
    /// base declared here. A base is read once, wherever it is reached again.
    fn inherited(&mut self, instance: Node<'t>, name: &str) -> Option<String> {
        let key = (instance.id(), name.to_string());
        if let Some(known) = self.inherited.get(&key) {
            return known.clone();
        }
        let found = self.inherited_field(instance, name);
        self.inherited.insert(key, found.clone());
        found
    }
    fn inherited_field(&mut self, instance: Node<'t>, name: &str) -> Option<String> {
        let clauses = |class: Node<'t>| {
            children(class)
                .into_iter()
                .filter(|c| c.kind() == "extends_clause")
        };
        let mut seen = HashSet::new();
        let mut pending: Vec<Node<'t>> = if instance.kind() == "instance_expression" {
            vec![instance]
        } else {
            clauses(instance).collect()
        };
        while let Some(node) = pending.pop() {
            in_time();
            if node.kind() != "type_identifier" {
                pending.extend(named(node).into_iter().filter(|c| {
                    matches!(
                        c.kind(),
                        "type_identifier" | "generic_type" | "compound_type"
                    )
                }));
                continue;
            }
            let Some(base) = self.class(node).filter(|base| seen.insert(base.id())) else {
                continue;
            };
            let parts = children(base);
            for body in parts.iter().filter(|c| BODIES.contains(&c.kind())) {
                if let Some(stmt) = self.declared(*body).values.get(name).copied()
                    && stmt.kind() != "self_type"
                    && !self.private(stmt)
                {
                    return self.value(*body, name);
                }
            }
            for param in parts
                .iter()
                .filter(|c| c.kind() == "class_parameters")
                .flat_map(|c| named(*c))
            {
                if first_child(param, &["val", "var"]).is_some()
                    && !self.private(param)
                    && self.name(param) == name
                {
                    return Some(self.type_name(param.child_by_field_name("type")));
                }
            }
            pending.extend(clauses(base));
        }
        None
    }
    fn private(&self, stmt: Node<'_>) -> bool {
        children(stmt).into_iter().any(|c| {
            c.kind() == "modifiers"
                && self.text(Some(c)).split_whitespace().next() == Some("private")
        })
    }
    /// `Repo` for the expression `new Repo(...)`, else "".
    fn new_type(&mut self, node: Option<Node<'t>>) -> String {
        match node.map(unwrapped) {
            Some(n) if n.kind() == "instance_expression" => match n.named_child(0) {
                Some(class) => self.type_name(Some(class)),
                None => String::new(),
            },
            _ => String::new(),
        }
    }
    /// Type of the `name` declared directly in a block or body.
    fn value(&mut self, scope: Node<'t>, name: &str) -> Option<String> {
        let stmt = *self.declared(scope).values.get(name)?;
        let kind = stmt.kind();
        if kind == "self_type" {
            // `self: Other =>` may take a method from Other, and
            // `new Repo { self => }` from its own body.
            return Some(match self.instance(scope) {
                Some(instance)
                    if stmt.named_child_count() <= 1
                        && instance.kind() != "instance_expression" =>
                {
                    self.name(instance)
                }
                _ => String::new(),
            });
        }
        if kind == "object_definition" {
            return Some(if BLOCKS.contains(&scope.kind()) {
                String::new()
            } else {
                name.to_string()
            });
        }
        if VALUE_DEFINITIONS.contains(&kind) {
            if !value_pattern(stmt)
                .is_some_and(|p| matches!(p.kind(), "identifier" | "identifiers"))
            {
                return Some(String::new());
            }
            return Some(match stmt.child_by_field_name("type") {
                Some(declared) => self.type_name(Some(declared)),
                None => self.new_type(stmt.child_by_field_name("value")),
            });
        }
        if first_child(stmt, &["parameters"]).is_some() {
            return Some(String::new());
        }
        Some(self.type_name(stmt.child_by_field_name("return_type")))
    }
    /// Type `scope` itself gives `name`.
    fn bound(&mut self, scope: Node<'t>, name: &str) -> Option<String> {
        if let Some(ty) = self.declared(scope).bound.get(name).copied() {
            return Some(self.type_name(ty));
        }
        self.value(scope, name)
    }
    fn value_in_scope(&mut self, call: Node<'t>, name: &str) -> String {
        let mut scope = self.parent(call);
        while let Some(s) = scope {
            in_time();
            let mut bound = self.bound(s, name);
            if bound.is_none() && (OWNERS.contains(&s.kind()) || s.kind() == "instance_expression")
            {
                bound = self.inherited(s, name);
            }
            if let Some(bound) = bound {
                return bound;
            }
            scope = self.parent(s);
        }
        String::new()
    }
    /// The class definition, or `new Repo { ... }`, whose `this` holds at
    /// `node`.
    fn instance(&self, node: Node<'t>) -> Option<Node<'t>> {
        let mut scope = self.parent(node);
        while let Some(s) = scope {
            if OWNERS.contains(&s.kind())
                || s.kind() == "instance_expression" && first_child(s, &["template_body"]).is_some()
            {
                break;
            }
            scope = self.parent(s);
        }
        scope
    }
    /// What `receiver` of `call` (`receiver.m()`) is.
    pub(crate) fn receiver(&mut self, call: Node<'t>, receiver: Node<'t>) -> Receiver {
        let receiver = unwrapped(receiver);
        match receiver.kind() {
            // super[Base].m()
            "generic_function" => {
                let base = receiver
                    .child_by_field_name("type_arguments")
                    .filter(|_| self.text(receiver.child_by_field_name("function")) == "super")
                    .and_then(|named| named.named_child(0));
                Receiver::Type(self.type_name(base))
            }
            "identifier" => {
                let own = match self.text(Some(receiver)).as_str() {
                    "this" => "this",
                    "super" => "super",
                    name => return Receiver::Type(self.value_in_scope(call, name)),
                };
                let Some(instance) = self
                    .instance(call)
                    .filter(|i| i.kind() == "instance_expression")
                else {
                    return Receiver::Own(own);
                };
                // Inside `new Repo { ... }`, `this` is that Repo, not the
                // class around it, unless the body declares the method
                // itself: that one has no node.
                let callee = self.text(
                    call.named_child(0)
                        .and_then(|f| f.child_by_field_name("field")),
                );
                let declares = own == "this"
                    && children(instance).into_iter().any(|c| {
                        BODIES.contains(&c.kind()) && self.declared(c).values.contains_key(&callee)
                    });
                Receiver::Type(if declares {
                    String::new()
                } else {
                    self.new_type(Some(instance))
                })
            }
            "field_expression" => {
                let outer = self.text(receiver.child_by_field_name("value"));
                let field = self.text(receiver.child_by_field_name("field"));
                if field == "this" {
                    // Outer.this.m()
                    return Receiver::Type(outer);
                }
                let Some(instance) = self.instance(call).filter(|_| outer == "this") else {
                    return Receiver::Type(String::new());
                };
                // this.repo.m()
                let bodies = children(instance)
                    .into_iter()
                    .filter(|c| BODIES.contains(&c.kind()));
                for scope in std::iter::once(instance).chain(bodies) {
                    if let Some(bound) = self.bound(scope, &field) {
                        return Receiver::Type(bound);
                    }
                }
                Receiver::Type(self.inherited(instance, &field).unwrap_or_default())
            }
            _ => Receiver::Type(self.new_type(Some(receiver))),
        }
    }
}

/// `node` without the parentheses around it.
fn unwrapped(node: Node<'_>) -> Node<'_> {
    let mut node = node;
    while node.kind() == "parenthesized_expression"
        && node.named_child_count() == 1
        && let Some(inner) = node.named_child(0)
    {
        node = inner;
    }
    node
}
fn value_pattern(stmt: Node<'_>) -> Option<Node<'_>> {
    stmt.child_by_field_name("pattern")
        .or_else(|| stmt.child_by_field_name("name"))
}

/// `_scala_linearization` without `class` itself: its in-file bases, in the
/// order Scala looks a member up. The rightmost base comes first, and a base
/// reached twice counts where it comes last, so an override precedes what it
/// overrides. That is the reverse of the order in which a depth-first walk
/// leaves the bases. Only the [`MAX_ANCESTORS`] nearest are read.
fn linearization(class: &str, bases: &BTreeMap<String, Vec<String>>) -> Vec<String> {
    let mut near = BTreeSet::new();
    let mut level = vec![class.to_string()];
    while !level.is_empty() {
        near.extend(level.iter().cloned());
        level = next_bases(bases, &level, &near);
    }
    let of = |class: &str| bases.get(class).map_or(&[][..], Vec::as_slice);
    let mut entered = HashSet::from([class]);
    let mut order = vec![];
    let mut stack = vec![(class, of(class).iter())];
    while let Some((current, rest)) = stack.last_mut() {
        if let Some(base) = rest.next() {
            if near.contains(base) && entered.insert(base) {
                stack.push((base, of(base).iter()));
            }
        } else {
            order.push(current.to_string());
            stack.pop();
        }
    }
    order.pop();
    order.reverse();
    order
}

/// The types of one Scala file by name, the classes nested in each, and the
/// methods a member call can bind.
#[derive(Default)]
pub(crate) struct ScalaMembers {
    pub types: HashMap<String, Vec<String>>,
    /// `(outer class, name)` to class, for `Outer.Inner(...)`.
    pub nested: HashMap<(String, String), String>,
    /// The methods with a body.
    pub concrete: HashSet<String>,
    found: HashMap<(String, String, bool), Option<String>>,
}

impl ScalaMembers {
    /// `_scala_member_target`: the `callee` that `owner` declares or inherits
    /// in this file. `inherited` (`super.m()`) skips the owner's own. A method
    /// with a body wins over one a later trait only declares.
    pub(crate) fn target(
        &mut self,
        owner: &str,
        callee: &str,
        methods: &BTreeMap<(String, String), String>,
        bases: &BTreeMap<String, Vec<String>>,
        inherited: bool,
    ) -> Option<String> {
        let key = (owner.to_string(), callee.to_string(), inherited);
        if let Some(known) = self.found.get(&key) {
            return known.clone();
        }
        in_time();
        let method = |class: &str| methods.get(&(class.to_string(), callee.to_string()));
        let own = method(owner).filter(|_| !inherited);
        let target = own.cloned().or_else(|| {
            let found: Vec<&String> = linearization(owner, bases)
                .iter()
                .filter_map(|class| method(class))
                .collect();
            found
                .iter()
                .find(|id| self.concrete.contains(**id))
                .or(found.first())
                .map(|id| (*id).clone())
        });
        self.found.insert(key, target.clone());
        target
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bases(pairs: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
        pairs
            .iter()
            .map(|(class, of)| {
                (
                    class.to_string(),
                    of.iter().map(|b| b.to_string()).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn the_rightmost_base_comes_first_and_a_shared_one_last() {
        let diamond = bases(&[
            ("D", &["B", "C"]),
            ("B", &["A"]),
            ("C", &["A"]),
            ("A", &["Root"]),
        ]);
        assert_eq!(linearization("D", &diamond), ["C", "B", "A", "Root"]);
        // C extends B: B stays behind it though D names B first.
        let nested = bases(&[("D", &["B", "C"]), ("C", &["B"]), ("B", &["A"])]);
        assert_eq!(linearization("D", &nested), ["C", "B", "A"]);
        assert!(linearization("Lone", &diamond).is_empty());
    }

    #[test]
    fn a_cycle_ends_and_a_long_chain_stops() {
        let cycle = bases(&[("A", &["B"]), ("B", &["A"])]);
        assert_eq!(linearization("A", &cycle), ["B"]);
        let chain: BTreeMap<String, Vec<String>> = (0..5000)
            .map(|i| (format!("C{i}"), vec![format!("C{}", i + 1)]))
            .collect();
        let order = linearization("C0", &chain);
        assert_eq!(order.first().map(String::as_str), Some("C1"));
        assert!(order.len() <= MAX_ANCESTORS);
    }
}
