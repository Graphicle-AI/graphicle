// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/engine.py
//! Binding and receiver scopes from graphify/extractors/engine.py.
use super::{base::read_text, engine_types::*, models::LanguageConfig};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::Node;
/// `PYTEST_FIXTURE_UNTYPED` (0.9.92, #4332): a fixture whose returned type is
/// unknown still shadows one further up.
pub const PYTEST_FIXTURE_UNTYPED: &str = "?";
/// `_python_is_test_module`: a `conftest.py`, `test_*.py` or `*_test.py`.
pub fn python_is_test_module(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let name = normalized.rsplit('/').next().unwrap_or("");
    name == "conftest.py"
        || (name.starts_with("test_") && name.ends_with(".py"))
        || name.ends_with("_test.py")
}
/// `_python_is_pytest_fixture`: decorated `@pytest.fixture`, `@fixture` or
/// `@pytest_asyncio.fixture`, with or without arguments.
pub fn python_is_pytest_fixture(func: Node<'_>, source: &[u8]) -> bool {
    let Some(parent) = func
        .parent()
        .filter(|p| p.kind_name() == "decorated_definition")
    else {
        return false;
    };
    children(parent)
        .into_iter()
        .filter(|d| d.kind_name() == "decorator")
        .any(|d| {
            let mut expr = named(d).into_iter().next();
            if expr.is_some_and(|e| e.kind_name() == "call") {
                expr = expr.and_then(|e| e.child_by_field_name("function"));
            }
            expr.is_some_and(|e| {
                ["pytest.fixture", "fixture", "pytest_asyncio.fixture"]
                    .contains(&read_text(e, source).as_str())
            })
        })
}
/// `_python_annotation_class`: `Client`, `mod.Client`, or the item of
/// `Iterator[Client]` / `Generator[Client, None, None]` (a yield fixture).
fn python_annotation_class(type_node: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    let mut node = type_node;
    while let Some(n) = node.filter(|n| n.kind_name() == "type") {
        node = named(n).into_iter().next();
    }
    let node = node?;
    if node.kind_name() == "generic_type" {
        let parts = named(node);
        let head = parts
            .iter()
            .find(|c| matches!(c.kind_name(), "identifier" | "attribute"))?;
        let params = parts.iter().find(|c| c.kind_name() == "type_parameter")?;
        let head = read_text(*head, source);
        if ![
            "Iterator",
            "Iterable",
            "Generator",
            "AsyncIterator",
            "AsyncIterable",
            "AsyncGenerator",
        ]
        .contains(&head.rsplit('.').next().unwrap_or(""))
        {
            return None;
        }
        return python_annotation_class(named(*params).into_iter().next(), source);
    }
    if !matches!(node.kind_name(), "identifier" | "attribute") {
        return None;
    }
    let text = read_text(node, source);
    let name = text.rsplit('.').next().unwrap_or("");
    name.chars()
        .next()
        .is_some_and(char::is_uppercase)
        .then(|| name.to_string())
}
/// `_python_fixture_type`: the class a fixture returns or yields, from its
/// return annotation, else every `return` / `yield` naming one class
/// (`return CliRunner()`, `yield client` after `client = Client()`); anything
/// else is [`PYTEST_FIXTURE_UNTYPED`].
pub fn python_fixture_type(func: Node<'_>, source: &[u8], locals: &PythonBindings) -> String {
    if let Some(ret) = func.child_by_field_name("return_type") {
        return python_annotation_class(Some(ret), source)
            .unwrap_or_else(|| PYTEST_FIXTURE_UNTYPED.into());
    }
    let mut found: BTreeSet<Option<String>> = BTreeSet::new();
    let mut stack = func
        .child_by_field_name("body")
        .map(children)
        .unwrap_or_default();
    while let Some(node) = stack.pop() {
        if matches!(
            node.kind_name(),
            "function_definition" | "class_definition" | "lambda"
        ) {
            continue;
        }
        if !matches!(node.kind_name(), "return_statement" | "yield") {
            stack.extend(children(node));
            continue;
        }
        let Some(value) = named(node).into_iter().next() else {
            continue;
        };
        if value.kind_name() == "call" {
            let name = value
                .child_by_field_name("function")
                .filter(|f| matches!(f.kind_name(), "identifier" | "attribute"))
                .map(|f| {
                    let text = read_text(f, source);
                    text.rsplit('.').next().unwrap_or("").to_string()
                })
                .unwrap_or_default();
            found.insert(
                name.chars()
                    .next()
                    .is_some_and(char::is_uppercase)
                    .then_some(name),
            );
        } else if value.kind_name() == "identifier" {
            found.insert(locals.get(&read_text(value, source)).cloned().flatten());
        } else {
            found.insert(None);
        }
    }
    if found.len() == 1
        && let Some(Some(only)) = found.into_iter().next()
        && !only.is_empty()
    {
        return only;
    }
    PYTEST_FIXTURE_UNTYPED.into()
}
/// `_python_untouched_params`: parameters with no annotation and no default
/// that the body never rebinds, the ones pytest may fill with a fixture.
pub fn python_untouched_params(func: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let mut names = func
        .child_by_field_name("parameters")
        .map(children)
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.kind_name() == "identifier")
        .map(|c| read_text(c, source))
        .collect::<BTreeSet<_>>();
    let mut rebound = BTreeSet::new();
    let mut stack = func
        .child_by_field_name("body")
        .map(children)
        .unwrap_or_default();
    while let Some(node) = stack.pop() {
        if matches!(
            node.kind_name(),
            "function_definition" | "class_definition" | "lambda"
        ) {
            continue;
        }
        match node.kind_name() {
            "assignment" | "augmented_assignment" | "for_statement" | "for_in_clause" => {
                python_collect_assignment_targets(
                    node.child_by_field_name("left"),
                    source,
                    &mut rebound,
                )
            }
            "named_expression" => python_collect_assignment_targets(
                node.child_by_field_name("name"),
                source,
                &mut rebound,
            ),
            "as_pattern_target" | "global_statement" | "nonlocal_statement"
            | "delete_statement" => {
                let mut ids = vec![node];
                while let Some(current) = ids.pop() {
                    if current.kind_name() == "identifier" {
                        rebound.insert(read_text(current, source));
                    }
                    ids.extend(children(current));
                }
            }
            _ => {}
        }
        stack.extend(children(node));
    }
    names.retain(|n| !rebound.contains(n) && n != "self" && n != "cls");
    names
}
pub fn python_collect_assignment_targets(
    node: Option<Node<'_>>,
    source: &[u8],
    out: &mut BTreeSet<String>,
) {
    let Some(n) = node else { return };
    if n.kind_name() == "identifier" {
        out.insert(read_text(n, source));
    } else if matches!(
        n.kind_name(),
        "pattern_list" | "tuple_pattern" | "list_pattern"
    ) {
        for c in children(n) {
            python_collect_assignment_targets(Some(c), source, out)
        }
    }
}
/// `_python_collect_as_target` (Graphify 0.9.132, #6166): the names the
/// `as` target of a `with_item` or `except_clause` binds. The grammar puts
/// the target on a nested `as_pattern` (`with_item -> as_pattern[alias] ->
/// as_pattern_target`), not on the item itself.
fn python_collect_as_target(node: Node<'_>, source: &[u8], out: &mut BTreeSet<String>) {
    let alias = node.child_by_field_name("alias").or_else(|| {
        named(node)
            .into_iter()
            .find(|c| c.kind_name() == "as_pattern")
            .and_then(|p| p.child_by_field_name("alias"))
    });
    let mut pending: Vec<Node<'_>> = alias.into_iter().collect();
    while let Some(n) = pending.pop() {
        match n.kind_name() {
            "identifier" => {
                out.insert(read_text(n, source));
            }
            // `as (a, b)` / `as [a, *b]` parse as expression nodes here.
            "as_pattern_target"
            | "tuple"
            | "list"
            | "list_splat"
            | "parenthesized_expression"
            | "pattern_list"
            | "tuple_pattern"
            | "list_pattern" => pending.extend(named(n)),
            _ => {}
        }
    }
}
/// `_python_collect_case_captures` (Graphify 0.9.132, #6166): the names a
/// `match` case pattern captures. A bare name binds a local; a dotted value
/// pattern, a class pattern's class and a keyword pattern's keyword bind
/// nothing.
fn python_collect_case_captures(node: Node<'_>, source: &[u8], out: &mut BTreeSet<String>) {
    match node.kind_name() {
        "dotted_name" => {
            let parts = named(node)
                .into_iter()
                .filter(|c| c.kind_name() == "identifier")
                .collect::<Vec<_>>();
            if let [one] = parts[..] {
                out.insert(read_text(one, source));
            }
        }
        "splat_pattern" | "as_pattern" => {
            for child in named(node) {
                if child.kind_name() == "identifier" {
                    out.insert(read_text(child, source));
                } else {
                    python_collect_case_captures(child, source, out);
                }
            }
        }
        "class_pattern" => {
            for child in named(node) {
                if child.kind_name() != "dotted_name" {
                    python_collect_case_captures(child, source, out);
                }
            }
        }
        "keyword_pattern" => {
            for child in named(node).into_iter().skip(1) {
                python_collect_case_captures(child, source, out);
            }
        }
        "dict_pattern" => {
            let mut cursor = node.walk();
            let values = node
                .children_by_field_name("value", &mut cursor)
                .collect::<Vec<_>>();
            for child in values {
                python_collect_case_captures(child, source, out);
            }
            for child in named(node) {
                if child.kind_name() == "splat_pattern" {
                    python_collect_case_captures(child, source, out);
                }
            }
        }
        _ => {
            for child in named(node) {
                python_collect_case_captures(child, source, out);
            }
        }
    }
}
fn python_bind_walk_with(
    n: Node<'_>,
    source: &[u8],
    out: &mut BTreeSet<String>,
    with_alias: bool,
    comprehension_targets: bool,
) {
    for child in children(n) {
        if matches!(
            child.kind_name(),
            "function_definition" | "class_definition" | "lambda"
        ) {
            continue;
        }
        match child.kind_name() {
            "assignment" | "for_statement" => {
                python_collect_assignment_targets(child.child_by_field_name("left"), source, out)
            }
            "for_in_clause" if comprehension_targets => {
                python_collect_assignment_targets(child.child_by_field_name("left"), source, out)
            }
            "named_expression" => {
                python_collect_assignment_targets(child.child_by_field_name("name"), source, out)
            }
            "with_statement" if with_alias => {
                for clause in children(child)
                    .into_iter()
                    .filter(|c| c.kind_name() == "with_clause")
                {
                    for item in children(clause)
                        .into_iter()
                        .filter(|c| c.kind_name() == "with_item")
                    {
                        python_collect_as_target(item, source, out)
                    }
                }
            }
            // `except E as e` and `except* E as e`, and `match` captures
            // (Graphify 0.9.132, #6166).
            "except_clause" if with_alias => python_collect_as_target(child, source, out),
            "case_clause" if with_alias => {
                for pattern in children(child)
                    .into_iter()
                    .filter(|c| c.kind_name() == "case_pattern")
                {
                    python_collect_case_captures(pattern, source, out);
                }
            }
            _ => {}
        }
        python_bind_walk_with(child, source, out, with_alias, comprehension_targets);
    }
}
pub fn python_local_bound_names(n: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    python_local_bound_names_with(n, source, true)
}
/// `_python_local_bound_names(..., comprehension_targets=...)`: with false,
/// comprehension `for` targets are left out; Python binds them in the
/// comprehension's own scope, so a nested function does not see them
/// (Graphify 0.9.127, #5658).
pub fn python_local_bound_names_with(
    n: Node<'_>,
    source: &[u8],
    comprehension_targets: bool,
) -> BTreeSet<String> {
    let mut out = python_param_names(n.child_by_field_name("parameters"), source);
    if let Some(body) = n.child_by_field_name("body") {
        python_bind_walk_with(body, source, &mut out, true, comprehension_targets)
    }
    out
}
/// `_python_global_names` (Graphify 0.9.127, #5658): the names a Python
/// function declares `global` (not in nested scopes).
pub fn python_global_names(func: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut stack = func
        .child_by_field_name("body")
        .map(children)
        .unwrap_or_default();
    while let Some(child) = stack.pop() {
        match child.kind_name() {
            "function_definition" | "class_definition" | "lambda" => {}
            "global_statement" => names.extend(
                children(child)
                    .into_iter()
                    .filter(|c| c.kind_name() == "identifier")
                    .map(|c| read_text(c, source)),
            ),
            _ => stack.extend(children(child)),
        }
    }
    names
}
/// Each Python function's locals (comprehension targets left out), the names
/// it declares `global` and those its own imports bind, by node id.
pub type PythonReceiverLocals =
    std::collections::HashMap<usize, (BTreeSet<String>, BTreeSet<String>, BTreeSet<String>)>;
/// `_python_receiver_bound_locally` (Graphify 0.9.133, #6169): whether the
/// receiver `name` at `call` is a comprehension target, or a parameter or
/// local of an enclosing function, so a value and never the module or class
/// of that name imported at file level. Graphicle: an inner function's own
/// `import name` is the module, whatever an outer function calls `name`.
pub fn python_receiver_bound_locally(
    call: Node<'_>,
    name: &str,
    source: &[u8],
    cache: &mut PythonReceiverLocals,
) -> bool {
    let mut node = call;
    while let Some(parent) = node.parent() {
        match parent.kind_name() {
            "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression" => {
                let clauses = named(parent)
                    .into_iter()
                    .filter(|c| c.kind_name() == "for_in_clause")
                    .collect::<Vec<_>>();
                // Python evaluates the first iterable in the enclosing scope.
                let first_iterable = clauses.first() == Some(&node)
                    && node.child_by_field_name("right").is_some_and(|right| {
                        right.start_byte() <= call.start_byte()
                            && call.start_byte() < right.end_byte()
                    });
                if !first_iterable {
                    let mut names = BTreeSet::new();
                    for clause in clauses {
                        python_collect_assignment_targets(
                            clause.child_by_field_name("left"),
                            source,
                            &mut names,
                        );
                    }
                    if names.contains(name) {
                        return true;
                    }
                }
            }
            "function_definition" if parent.child_by_field_name("body") == Some(node) => {
                let (locals, globals, imports) = cache.entry(parent.id()).or_insert_with(|| {
                    (
                        python_local_bound_names_with(parent, source, false),
                        python_global_names(parent, source),
                        super::engine_calls::python_local_import_names(parent, source),
                    )
                });
                if globals.contains(name) {
                    return false;
                }
                if locals.contains(name) {
                    return true;
                }
                if imports.contains(name) {
                    return false;
                }
            }
            _ => {}
        }
        // A class body still closes over a surrounding function's locals.
        node = parent;
    }
    false
}
pub fn python_module_bound_names(root: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    python_module_bound_names_with(root, source, true)
}
/// `_python_module_bound_names(..., comprehension_targets=...)` (Graphify
/// 0.9.129, #5927): with false, comprehension `for` targets, which a
/// function of the module does not see, are left out.
pub fn python_module_bound_names_with(
    root: Node<'_>,
    source: &[u8],
    comprehension_targets: bool,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    python_bind_walk_with(root, source, &mut out, false, comprehension_targets);
    out
}
fn upper_initial(s: &str) -> bool {
    s.chars().next().is_some_and(char::is_uppercase)
}
/// Python class bindings of one scope: `name -> Some(Class)` when every
/// binding names that one class, `None` when the name is bound otherwise.
pub type PythonBindings = BTreeMap<String, Option<String>>;
/// Python locals bound to a member-call result (`task = svc.make()`), by the
/// exact byte span of that call (Graphify 0.9.96): the corpus resolver types
/// them from the resolved method's return annotation.
pub type PythonFactories = BTreeMap<String, [usize; 2]>;
/// One binding of [`python_local_class_bindings`]: a class, or the span of
/// the member call whose result the name holds.
#[derive(Clone, PartialEq)]
enum PyBound {
    Class(String),
    Site([usize; 2]),
}
/// `_python_dotted_name` (Graphify 0.9.132, #6168): `a.b.c` when `node` is
/// an attribute chain of plain names, else `None`: only a spelled-out module
/// path can name an imported module.
pub fn python_dotted_name(node: Node<'_>, source: &[u8]) -> Option<String> {
    let mut parts = vec![];
    let mut current = node;
    while current.kind_name() == "attribute" {
        let attr = current
            .child_by_field_name("attribute")
            .filter(|a| a.kind_name() == "identifier")?;
        parts.push(read_text(attr, source));
        current = current.child_by_field_name("object")?;
    }
    if current.kind_name() != "identifier" {
        return None;
    }
    parts.push(read_text(current, source));
    parts.reverse();
    Some(parts.join("."))
}
/// `_python_self_attr` (0.9.80, #2860): `X` when `node` is `self.X`.
pub fn python_self_attr(node: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    let node = node.filter(|n| n.kind_name() == "attribute")?;
    let obj = node.child_by_field_name("object")?;
    let attr = node.child_by_field_name("attribute")?;
    (read_text(obj, source) == "self").then(|| read_text(attr, source))
}
/// `_python_self_attr_bindings` (0.9.80, #2860): `(attr, class)` for every
/// `self.attr = ...` in a method body. The class is the annotation
/// (`self.attr: T = ...`) or the bare class of `self.attr = Ctor(...)`, and
/// None for any other value so the caller can poison the field;
/// `self.attr = None` binds nothing. An unchanged typed parameter or local
/// carries its class through `self.attr = value` (Graphify 0.9.96).
pub fn python_self_attr_bindings(
    body: Node<'_>,
    source: &[u8],
    local_types: Option<&PythonBindings>,
) -> Vec<(String, Option<String>)> {
    let mut out = vec![];
    let mut stack = named(body);
    while let Some(node) = stack.pop() {
        if matches!(
            node.kind_name(),
            "function_definition" | "class_definition" | "lambda"
        ) {
            continue;
        }
        stack.extend(named(node));
        if node.kind_name() != "assignment" {
            continue;
        }
        let Some(left) = node.child_by_field_name("left") else {
            continue;
        };
        let mut value = node.child_by_field_name("type");
        let mut bound_type = None;
        if value.is_none()
            && let Some(right) = node.child_by_field_name("right")
        {
            if right.kind_name() == "none" {
                continue;
            }
            if right.kind_name() == "identifier" {
                bound_type = local_types
                    .and_then(|types| types.get(&read_text(right, source)))
                    .cloned()
                    .flatten();
            }
            value = if right.kind_name() == "call" {
                right.child_by_field_name("function")
            } else {
                None
            };
        }
        let name = value
            .map(|v| read_text(v, source))
            .or(bound_type)
            .unwrap_or_default();
        let typed = crate::extract_python::is_identifier(&name) && upper_initial(&name);
        // Only a whole-target assignment types the field; every element of a
        // tuple unpacking is poisoned.
        let whole = left.kind_name() != "pattern_list";
        let targets = if whole { vec![left] } else { named(left) };
        for target in targets {
            if let Some(attr) = python_self_attr(Some(target), source).filter(|a| !a.is_empty()) {
                out.push((attr, (typed && whole).then(|| name.clone())));
            }
        }
    }
    out
}
/// `_python_local_class_bindings` (0.9.80, #4198): `name -> Class` for the
/// parameters and locals of one Python function, from a class annotation, a
/// constructor call or a `with Ctor(...) as name`. The table is
/// flow-insensitive, so a name bound to anything else anywhere in the
/// function maps to None; names bound inside a lambda or a nested class body
/// are poisoned, never typed. A local assigned a member-call result
/// (`task = svc.make()`) is kept apart, by that call's byte span, under the
/// same poison rules (Graphify 0.9.96).
pub fn python_local_class_bindings(
    body: Node<'_>,
    source: &[u8],
) -> (PythonBindings, PythonFactories) {
    struct Scan<'s> {
        source: &'s [u8],
        bindings: BTreeMap<String, Option<PyBound>>,
        poison_only: bool,
    }
    impl Scan<'_> {
        fn text(&self, n: Node<'_>) -> String {
            read_text(n, self.source)
        }
        fn bind(&mut self, name: String, class: Option<String>) {
            self.bind_to(name, class.map(PyBound::Class));
        }
        fn bind_to(&mut self, name: String, class: Option<PyBound>) {
            match class {
                Some(class)
                    if !self.poison_only
                        && self
                            .bindings
                            .get(&name)
                            .is_none_or(|v| v.as_ref() == Some(&class)) =>
                {
                    self.bindings.entry(name).or_insert(Some(class));
                }
                _ => {
                    self.bindings.insert(name, None);
                }
            }
        }
        fn poison(&mut self, target: Option<Node<'_>>) {
            let mut names = BTreeSet::new();
            python_collect_assignment_targets(target, self.source, &mut names);
            for name in names {
                self.bindings.insert(name, None);
            }
        }
        fn poison_identifiers(&mut self, node: Node<'_>) {
            let mut stack = vec![node];
            while let Some(cur) = stack.pop() {
                if cur.kind_name() == "identifier" {
                    let name = self.text(cur);
                    self.bindings.insert(name, None);
                }
                stack.extend(children(cur));
            }
        }
        fn visit(&mut self, n: Node<'_>) {
            for child in children(n) {
                match child.kind_name() {
                    "function_definition" => {
                        // Its own caller, but `nonlocal c` inside it can rebind
                        // this function's `c`.
                        let mut stack = vec![child];
                        while let Some(cur) = stack.pop() {
                            if cur.kind_name() == "nonlocal_statement" {
                                self.poison_identifiers(cur);
                            }
                            stack.extend(children(cur));
                        }
                        continue;
                    }
                    "lambda" | "class_definition" => {
                        if child.kind_name() == "lambda"
                            && let Some(params) = child.child_by_field_name("parameters")
                        {
                            self.poison_identifiers(params);
                        }
                        let outer = std::mem::replace(&mut self.poison_only, true);
                        self.visit(child);
                        self.poison_only = outer;
                        continue;
                    }
                    "case_pattern" | "import_statement" | "import_from_statement" => {
                        self.poison_identifiers(child);
                        continue;
                    }
                    "assignment" => {
                        let left = child.child_by_field_name("left");
                        match left.filter(|l| l.kind_name() == "identifier") {
                            Some(left) => {
                                let name = self.text(left);
                                let annotation = child.child_by_field_name("type");
                                let right = child.child_by_field_name("right");
                                if annotation.is_some() {
                                    let class = python_class_ref(annotation, self.source);
                                    self.bind(name, class);
                                } else if let Some(right) =
                                    right.filter(|r| r.kind_name() == "call")
                                {
                                    let function = right.child_by_field_name("function");
                                    let class = python_class_ref(function, self.source);
                                    if class.is_none()
                                        && function.is_some_and(|f| f.kind_name() == "attribute")
                                    {
                                        let site = [right.start_byte(), right.end_byte()];
                                        self.bind_to(name, Some(PyBound::Site(site)));
                                    } else {
                                        self.bind(name, class);
                                    }
                                } else {
                                    self.bindings.insert(name, None);
                                }
                            }
                            None => self.poison(left),
                        }
                    }
                    "augmented_assignment" => self.poison(child.child_by_field_name("left")),
                    "as_pattern" => {
                        let alias = child.child_by_field_name("alias");
                        let target = alias.and_then(|a| first_child(a, &["identifier"]));
                        let value = named(child).into_iter().next();
                        if let Some(target) = target {
                            let name = self.text(target);
                            if child.parent().is_some_and(|p| p.kind_name() == "with_item")
                                && let Some(value) = value.filter(|v| v.kind_name() == "call")
                            {
                                let class = python_class_ref(
                                    value.child_by_field_name("function"),
                                    self.source,
                                );
                                self.bind(name, class);
                            } else {
                                // `except E as e`, other patterns: not a constructor result.
                                self.bindings.insert(name, None);
                            }
                        } else if let Some(alias) = alias {
                            self.poison_identifiers(alias);
                        }
                    }
                    "for_statement" | "for_in_clause" => {
                        self.poison(child.child_by_field_name("left"))
                    }
                    "named_expression" => self.poison(child.child_by_field_name("name")),
                    "global_statement" | "nonlocal_statement" => {
                        for c in children(child) {
                            if c.kind_name() == "identifier" {
                                let name = self.text(c);
                                self.bindings.insert(name, None);
                            }
                        }
                    }
                    _ => {}
                }
                self.visit(child);
            }
        }
    }
    let mut scan = Scan {
        source,
        bindings: BTreeMap::new(),
        poison_only: false,
    };
    let params = body
        .parent()
        .filter(|f| f.kind_name() == "function_definition")
        .and_then(|f| f.child_by_field_name("parameters"));
    for name in python_param_names(params, source) {
        // An untyped parameter: unknown, and a later assignment must not type it.
        scan.bindings.insert(name, None);
    }
    if let Some(params) = params {
        for child in children(params) {
            if !matches!(
                child.kind_name(),
                "typed_parameter" | "typed_default_parameter"
            ) {
                continue;
            }
            if let Some(name) = child
                .child_by_field_name("name")
                .or_else(|| first_child(child, &["identifier"]))
            {
                let name = read_text(name, source);
                scan.bindings.remove(&name);
                let class = python_class_ref(child.child_by_field_name("type"), source);
                scan.bind(name, class);
            }
        }
    }
    scan.visit(body);
    let mut factories = PythonFactories::new();
    let bindings = scan
        .bindings
        .into_iter()
        .map(|(name, bound)| match bound {
            Some(PyBound::Class(class)) => (name, Some(class)),
            Some(PyBound::Site(site)) => {
                factories.insert(name.clone(), site);
                (name, None)
            }
            None => (name, None),
        })
        .collect();
    (bindings, factories)
}
/// `_python_is_overload` (Graphify 0.9.128, 124796a4): `@overload`,
/// `@typing.overload` or `@t.overload`, a stub Python discards.
pub fn python_is_overload(func: Node<'_>, source: &[u8]) -> bool {
    let Some(parent) = func
        .parent()
        .filter(|p| p.kind_name() == "decorated_definition")
    else {
        return false;
    };
    children(parent)
        .into_iter()
        .filter(|d| d.kind_name() == "decorator")
        .any(|decorator| {
            let text = named(decorator)
                .into_iter()
                .next()
                .map(|e| read_text(e, source))
                .unwrap_or_default();
            text == "overload" || text.ends_with(".overload")
        })
}
/// `_python_is_property` (0.9.87, #4337): `@property`, `@cached_property` or
/// `@x.getter`; reading the attribute runs the function.
pub fn python_is_property(func: Node<'_>, source: &[u8]) -> bool {
    let Some(parent) = func
        .parent()
        .filter(|p| p.kind_name() == "decorated_definition")
    else {
        return false;
    };
    children(parent)
        .into_iter()
        .filter(|d| d.kind_name() == "decorator")
        .any(|decorator| {
            let text = named(decorator)
                .into_iter()
                .next()
                .map(|e| read_text(e, source))
                .unwrap_or_default();
            matches!(
                text.as_str(),
                "property" | "cached_property" | "functools.cached_property"
            ) || text.ends_with(".getter")
        })
}
/// `_same_node`: nodes compared by span and type, as upstream does.
fn same_node(a: Option<Node<'_>>, b: Option<Node<'_>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => {
            (a.start_byte(), a.end_byte(), a.kind_name())
                == (b.start_byte(), b.end_byte(), b.kind_name())
        }
        _ => false,
    }
}
/// `_python_attribute_is_store`: `x.a = ...`, `for x.a in ...` and `del x.a`
/// write `a`; `x.a += ...` reads it first.
fn python_attribute_is_store(node: Node<'_>) -> bool {
    let mut child = node;
    let mut parent = node.parent();
    while let Some(p) = parent.filter(|p| {
        matches!(
            p.kind_name(),
            "pattern_list" | "tuple_pattern" | "list_pattern"
        )
    }) {
        child = p;
        parent = p.parent();
    }
    let Some(parent) = parent else { return false };
    if matches!(
        parent.kind_name(),
        "assignment" | "for_statement" | "for_in_clause"
    ) {
        return same_node(parent.child_by_field_name("left"), Some(child));
    }
    parent.kind_name() == "delete_statement"
}
/// `_python_property_reads` (0.9.87, #4337): raw calls for attribute reads
/// that may run a `@property` getter, recorded only where the receiver is
/// typed the way a member call's would be: `self.a` (minus the fields the
/// class assigns), a typed local or parameter, and `self.X.a` with `X` bound
/// to one class. The resolver keeps only targets marked `_py_property`.
pub fn python_property_reads(
    bodies: &[(String, Node<'_>)],
    source: &[u8],
    path: &str,
    var_types: &BTreeMap<String, PythonBindings>,
    attr_types: &BTreeMap<String, PythonBindings>,
    method_owner: &BTreeMap<String, String>,
) -> Vec<serde_json::Value> {
    use serde_json::json;
    let empty = PythonBindings::new();
    let mut out = vec![];
    for (caller, body) in bodies {
        let owner = method_owner.get(caller).map(String::as_str).unwrap_or("");
        let fields = attr_types.get(owner).unwrap_or(&empty);
        let mut stack = children(*body);
        while let Some(node) = stack.pop() {
            if matches!(
                node.kind_name(),
                "function_definition" | "class_definition" | "lambda"
            ) {
                continue;
            }
            stack.extend(children(node));
            if node.kind_name() != "attribute" {
                continue;
            }
            // A method call: the call walk owns it.
            if node.parent().is_some_and(|p| {
                p.kind_name() == "call" && same_node(p.child_by_field_name("function"), Some(node))
            }) || python_attribute_is_store(node)
            {
                continue;
            }
            let (Some(obj), Some(attr)) = (
                node.child_by_field_name("object"),
                node.child_by_field_name("attribute"),
            ) else {
                continue;
            };
            let attr = read_text(attr, source);
            let mut entry = json!({
                "caller_nid": caller,
                "callee": attr,
                "is_member_call": true,
                "source_file": path,
                "source_location": format!("L{}", node.start_position().row + 1),
                "_python_attr_read": true,
            });
            if obj.kind_name() == "identifier" {
                let name = read_text(obj, source);
                if name == "self" {
                    if owner.is_empty() || fields.contains_key(&attr) {
                        continue;
                    }
                    entry["receiver"] = json!("self");
                } else {
                    let Some(class) = var_types
                        .get(caller)
                        .and_then(|t| t.get(&name))
                        .cloned()
                        .flatten()
                    else {
                        continue;
                    };
                    entry["receiver"] = json!(name);
                    entry["receiver_type"] = json!(class);
                }
            } else {
                let Some(self_attr) = python_self_attr(Some(obj), source).filter(|a| !a.is_empty())
                else {
                    continue;
                };
                let Some(class) = fields.get(&self_attr).cloned().flatten() else {
                    continue;
                };
                entry["receiver"] = json!(format!("self.{self_attr}"));
                entry["_python_self_attr_type"] = json!(class);
            }
            out.push(entry);
        }
    }
    out
}
/// `_python_condition_needs_type_checking` (Graphify 0.9.132, #6079): the
/// condition holds only while `TYPE_CHECKING` does: `TYPE_CHECKING`,
/// `<module>.TYPE_CHECKING`, parenthesized, or one operand of `and`.
fn python_condition_needs_type_checking(cond: Option<Node<'_>>, source: &[u8]) -> bool {
    // A worklist rather than recursion: a long `and` chain nests deeply.
    let mut pending: Vec<Node<'_>> = cond.into_iter().collect();
    while let Some(mut c) = pending.pop() {
        while c.kind_name() == "parenthesized_expression" && c.named_child_count() == 1 {
            match c.named_child(0) {
                Some(inner) => c = inner,
                None => break,
            }
        }
        let holds = match c.kind_name() {
            "attribute" => c
                .child_by_field_name("attribute")
                .is_some_and(|a| read_text(a, source) == "TYPE_CHECKING"),
            "identifier" => read_text(c, source) == "TYPE_CHECKING",
            "boolean_operator"
                if c.child_by_field_name("operator")
                    .is_some_and(|o| o.kind_name() == "and") =>
            {
                pending.extend(
                    ["left", "right"]
                        .iter()
                        .filter_map(|side| c.child_by_field_name(side)),
                );
                false
            }
            _ => false,
        };
        if holds {
            return true;
        }
    }
    false
}
/// `_python_under_type_checking` (0.9.80, #4179): `node` sits in the body of
/// an `if TYPE_CHECKING:` (or `if <module>.TYPE_CHECKING:`) block. The
/// `else:` branch and `if not TYPE_CHECKING:` run at import time.
/// Since Graphify 0.9.132 (#6079) also as one operand of `and` (`if
/// TYPE_CHECKING and DEBUG:`); `or` can run at import time.
pub fn python_under_type_checking(node: Node<'_>, source: &[u8]) -> bool {
    let mut child = node;
    let mut parent = node.parent();
    while let Some(p) = parent {
        if matches!(p.kind_name(), "if_statement" | "elif_clause")
            && p.child_by_field_name("consequence") == Some(child)
            && python_condition_needs_type_checking(p.child_by_field_name("condition"), source)
        {
            return true;
        }
        child = p;
        parent = p.parent();
    }
    false
}
pub fn js_collect_pattern_idents(n: Node<'_>, source: &[u8], bound: &mut BTreeSet<String>) {
    match n.kind_name() {
        "identifier" | "shorthand_property_identifier_pattern" => {
            bound.insert(read_text(n, source));
        }
        "type_annotation" => {}
        // `x = default` (and `{ x = default }`, Graphify 0.9.124, #5612):
        // only x is bound.
        "assignment_pattern" | "object_assignment_pattern" => {
            if let Some(left) = n.child_by_field_name("left") {
                js_collect_pattern_idents(left, source, bound)
            }
        }
        "pair_pattern" => {
            if let Some(value) = n.child_by_field_name("value") {
                js_collect_pattern_idents(value, source, bound)
            }
        }
        _ => {
            for c in named(n) {
                js_collect_pattern_idents(c, source, bound)
            }
        }
    }
}
fn js_bind_walk(n: Node<'_>, source: &[u8], bound: &mut BTreeSet<String>, module: bool) {
    for c in children(n) {
        if set("_JS_SCOPE_BOUNDARY").contains(c.kind_name()) {
            continue;
        }
        if c.kind_name() == "variable_declarator" {
            let collect = if module {
                c.child_by_field_name("value")
                    .is_none_or(|n| !set("_JS_FUNCTION_VALUE_TYPES").contains(n.kind_name()))
            } else {
                n.kind_name() == "variable_declaration"
            };
            if collect && let Some(name) = c.child_by_field_name("name") {
                js_collect_pattern_idents(name, source, bound)
            }
        } else if !module
            && c.kind_name() == "for_in_statement"
            && children(c).iter().any(|n| n.kind_name() == "var")
            && let Some(left) = c.child_by_field_name("left")
        {
            js_collect_pattern_idents(left, source, bound);
        }
        js_bind_walk(c, source, bound, module);
    }
}
/// `_js_enclosing_bound_names` (Graphify 0.9.110, #5217): the names bound
/// by every scope enclosing `node` up to the program: each enclosing
/// function's parameters and `var`s, and the `let`/`const`, loop and `catch`
/// bindings of each enclosing block. A closure body walked on its own never
/// sees them otherwise, and a captured name reads as a free reference.
pub fn js_enclosing_bound_names(node: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let mut bound = BTreeSet::new();
    let mut anc = node.parent();
    while let Some(a) = anc.filter(|a| a.kind_name() != "program") {
        let t = a.kind_name();
        if set("_JS_SCOPE_BOUNDARY").contains(t) && !matches!(t, "class_declaration" | "class") {
            bound.extend(js_local_bound_names(a, source));
        } else if matches!(t, "statement_block" | "for_statement") {
            bound.extend(js_direct_lexical_names(a, source));
        } else if t == "for_in_statement" {
            if let Some(left) = a.child_by_field_name("left") {
                js_collect_pattern_idents(left, source, &mut bound);
            }
        } else if t == "catch_clause"
            && let Some(param) = a.child_by_field_name("parameter")
        {
            js_collect_pattern_idents(param, source, &mut bound);
        }
        anc = a.parent();
    }
    bound
}
pub fn js_local_bound_names(n: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let mut bound = BTreeSet::new();
    for field in ["parameters", "parameter"] {
        if let Some(p) = n.child_by_field_name(field) {
            js_collect_pattern_idents(p, source, &mut bound)
        }
    }
    if let Some(body) = n.child_by_field_name("body") {
        js_bind_walk(body, source, &mut bound, false)
    }
    bound
}
pub fn js_direct_lexical_names(n: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    js_direct_lexical_names_with(n, source, true)
}
/// `_js_direct_lexical_names(..., ignore_require=...)`: a property-alias
/// lookup counts `const m = require(...)` as a binding too (0.9.122).
pub fn js_direct_lexical_names_with(
    n: Node<'_>,
    source: &[u8],
    ignore_require: bool,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for child in children(n)
        .into_iter()
        .filter(|c| c.kind_name() == "lexical_declaration")
    {
        for declarator in children(child)
            .into_iter()
            .filter(|c| c.kind_name() == "variable_declarator")
        {
            // A whole-module `const m = require('./m')` is the import itself,
            // not a rebinding of it (Graphify 0.9.106, #5114).
            if ignore_require
                && declarator
                    .child_by_field_name("value")
                    .filter(|v| v.kind_name() == "call_expression")
                    .and_then(|v| v.child_by_field_name("function"))
                    .is_some_and(|f| {
                        f.kind_name() == "identifier" && read_text(f, source) == "require"
                    })
            {
                continue;
            }
            if let Some(name) = declarator.child_by_field_name("name") {
                js_collect_pattern_idents(name, source, &mut out)
            }
        }
    }
    out
}
/// `_js_receiver_shadowed` (Graphify 0.9.102, #4963): a member call's
/// receiver is looked up through every lexical ancestor of the call, so an
/// inner function traced on its own still sees an outer rebinding. The
/// names each scope binds are kept by node, as upstream's
/// `bindings_by_scope`.
///
/// `_js_receiver_binding_scope` (Graphify 0.9.122, a6f205d2): the nearest
/// scope binding the name. The property-alias variant (`property_alias`)
/// stops at a `switch_body` (its case labels share one scope this index
/// does not model) and counts `require` bindings.
#[derive(Default)]
pub struct JsReceiverBindings {
    bound: BTreeMap<usize, BTreeSet<String>>,
    pub property_alias: bool,
    /// `bindings_by_scope["module_values"]`: [`js_module_value_names`] of
    /// the file, read once.
    module_values: Option<BTreeSet<String>>,
}

impl JsReceiverBindings {
    pub fn for_property_alias() -> Self {
        Self {
            property_alias: true,
            ..Default::default()
        }
    }
    /// `_js_type_receiver_shadowed` (Graphify 0.9.129, #5928): whether a
    /// parameter, local or module value hides the class `name` at
    /// `Name.method()`. A class read by its own name inside itself, and a
    /// class of a TS namespace, still mean the declaration; a function
    /// expression's own name is the function.
    pub fn type_receiver_shadowed(&mut self, n: Node<'_>, name: &str, source: &[u8]) -> bool {
        let mut scope = self.binding_scope(n, name, source);
        while let Some(s) = scope {
            if s.kind_name() == "program" {
                break;
            }
            let own_name = set("_JS_SCOPE_BOUNDARY")
                .contains(s.kind_name())
                .then(|| s.child_by_field_name("name"))
                .flatten();
            if own_name.is_none_or(|own| read_text(own, source) != name)
                || js_local_bound_names(s, source).contains(name)
            {
                return s
                    .parent()
                    .is_none_or(|p| !matches!(p.kind_name(), "internal_module" | "module"));
            }
            if matches!(
                s.kind_name(),
                "function_expression" | "function" | "generator_function"
            ) {
                return true;
            }
            scope = self.binding_scope(s, name, source);
        }
        if self.module_values.is_none() {
            let mut root = n;
            while let Some(p) = root.parent() {
                root = p;
            }
            self.module_values = Some(js_module_value_names(root, source));
        }
        self.module_values
            .as_ref()
            .is_some_and(|values| values.contains(name))
    }
    pub fn shadowed(&mut self, n: Node<'_>, name: Option<&str>, source: &[u8]) -> bool {
        let Some(name) = name.filter(|name| !name.is_empty()) else {
            return false;
        };
        self.binding_scope(n, name, source).is_some()
    }
    pub fn binding_scope<'t>(
        &mut self,
        n: Node<'t>,
        name: &str,
        source: &[u8],
    ) -> Option<Node<'t>> {
        let mut scope = n.parent();
        while let Some(s) = scope {
            if self.property_alias && s.kind_name() == "switch_body" {
                return Some(s);
            }
            let ignore_require = !self.property_alias;
            let bound = self
                .bound
                .entry(s.id())
                .or_insert_with(|| js_scope_bindings(s, source, ignore_require));
            if bound.contains(name) {
                return Some(s);
            }
            scope = s.parent();
        }
        None
    }
}

/// `_js_module_value_names` (Graphify 0.9.129, #5928): module-scope names
/// bound to a value that cannot be an imported class: functions, enums and
/// variables. A class, and a variable read from a module
/// (`require("./m").X`, `await import("./m")`, `ns.X`), can still be the
/// class.
pub fn js_module_value_names(root: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let mut modules: BTreeSet<String> = ["require", "import"].map(String::from).into();
    let mut values = BTreeSet::new();
    fn reads_module(value: Option<Node<'_>>, modules: &BTreeSet<String>, source: &[u8]) -> bool {
        let mut value = value;
        while let Some(v) = value {
            match v.kind_name() {
                "identifier" | "import" => return modules.contains(&read_text(v, source)),
                "member_expression" => value = v.child_by_field_name("object"),
                "call_expression" => {
                    return v.child_by_field_name("function").is_some_and(|f| {
                        matches!(read_text(f, source).as_str(), "require" | "import")
                    });
                }
                "await_expression" | "parenthesized_expression" | "as_expression" => {
                    value = v.named_child(0)
                }
                _ => return false,
            }
        }
        false
    }
    for statement in named(root) {
        if statement.kind_name() == "import_statement" {
            for clause in named(statement) {
                if clause.kind_name() != "import_clause" {
                    continue;
                }
                for item in named(clause) {
                    if item.kind_name() == "namespace_import" {
                        modules.extend(named(item).into_iter().map(|c| read_text(c, source)));
                    }
                }
            }
            continue;
        }
        let declaration = if statement.kind_name() == "export_statement" {
            statement.child_by_field_name("declaration")
        } else {
            Some(statement)
        };
        let Some(declaration) = declaration else {
            continue;
        };
        match declaration.kind_name() {
            "function_declaration" | "generator_function_declaration" | "enum_declaration" => {
                if let Some(own) = declaration.child_by_field_name("name") {
                    values.insert(read_text(own, source));
                }
            }
            "lexical_declaration" | "variable_declaration" => {
                for declarator in named(declaration) {
                    let pattern = (declarator.kind_name() == "variable_declarator")
                        .then(|| declarator.child_by_field_name("name"))
                        .flatten();
                    let Some(pattern) = pattern else { continue };
                    let value = declarator.child_by_field_name("value");
                    if value.is_some_and(|v| v.kind_name() == "class") {
                        continue;
                    }
                    if reads_module(value, &modules, source) {
                        js_collect_pattern_idents(pattern, source, &mut modules);
                    } else {
                        js_collect_pattern_idents(pattern, source, &mut values);
                    }
                }
            }
            _ => {}
        }
    }
    values
}

fn js_scope_bindings(scope: Node<'_>, source: &[u8], ignore_require: bool) -> BTreeSet<String> {
    let kind = scope.kind_name();
    let mut bound = BTreeSet::new();
    if set("_JS_SCOPE_BOUNDARY").contains(kind) {
        bound.extend(js_local_bound_names(scope, source));
        if !matches!(kind, "method_definition" | "arrow_function")
            && let Some(own) = scope.child_by_field_name("name")
        {
            bound.insert(read_text(own, source));
        }
    }
    if matches!(kind, "program" | "statement_block" | "for_statement") {
        bound.extend(js_direct_lexical_names_with(scope, source, ignore_require));
        for child in named(scope) {
            if matches!(
                child.kind_name(),
                "function_declaration"
                    | "generator_function_declaration"
                    | "class_declaration"
                    | "abstract_class_declaration"
                    | "enum_declaration"
            ) && let Some(declared) = child.child_by_field_name("name")
            {
                bound.insert(read_text(declared, source));
            }
        }
    }
    if matches!(kind, "catch_clause" | "for_in_statement") {
        let field = if kind == "catch_clause" {
            "parameter"
        } else {
            "left"
        };
        if let Some(pattern) = scope.child_by_field_name(field) {
            js_collect_pattern_idents(pattern, source, &mut bound);
        }
    }
    bound
}
/// `_js_import_is_type_only` (Graphify 0.9.103, #4992): an `import(...)`
/// call inside an unambiguous TypeScript type context (an annotation, a type
/// alias, `typeof`, an interface, a constraint or a type default) is an
/// import type, not a runtime dependency. The search stops at a statement
/// block or the program.
pub fn js_import_is_type_only(node: Node<'_>) -> bool {
    let mut node = Some(node);
    while let Some(n) = node {
        match n.kind() {
            "type_annotation"
            | "type_alias_declaration"
            | "type_query"
            | "interface_declaration"
            | "constraint"
            | "default_type" => return true,
            "statement_block" | "program" => break,
            _ => node = n.parent(),
        }
    }
    false
}
pub fn js_module_bound_names(root: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    js_bind_walk(root, source, &mut out, true);
    out
}
pub fn js_dispatch_value_idents(n: Node<'_>) -> Vec<Node<'_>> {
    children(n)
        .into_iter()
        .filter_map(|c| {
            if n.kind_name() == "object" {
                match c.kind_name() {
                    "pair" => c
                        .child_by_field_name("value")
                        .filter(|v| v.kind_name() == "identifier"),
                    "shorthand_property_identifier" => Some(c),
                    _ => None,
                }
            } else {
                (c.kind_name() == "identifier").then_some(c)
            }
        })
        .collect()
}
pub fn find_body<'a>(n: Node<'a>, config: &LanguageConfig) -> Option<Node<'a>> {
    n.child_by_field_name(&config.body_field).or_else(|| {
        children(n).into_iter().find(|c| {
            config
                .body_fallback_child_types
                .iter()
                .any(|t| t == c.kind_name())
        })
    })
}
pub fn get_cpp_func_name(n: Node<'_>, source: &[u8]) -> Option<String> {
    if matches!(
        n.kind_name(),
        "identifier"
            | "field_identifier"
            | "destructor_name"
            | "operator_name"
            | "qualified_identifier"
    ) {
        return Some(read_text(n, source));
    }
    if let Some(decl) = n.child_by_field_name("declarator") {
        return get_cpp_func_name(decl, source);
    }
    // A member declaration whose declarator wraps a function declarator
    // names that function (Graphify 0.9.106, c7141279).
    for c in children(n) {
        match c.kind_name() {
            "identifier" => return Some(read_text(c, source)),
            "function_declarator" => return get_cpp_func_name(c, source),
            _ => {}
        }
    }
    None
}
/// `_cpp_parameter_types` (Graphify 0.9.101, #3215): `param -> Class` from
/// the enclosing function's parameter list, by the rules of
/// [`cpp_local_var_types`]; an entry is never overwritten.
pub fn cpp_parameter_types(body: Node<'_>, source: &[u8], table: &mut BTreeMap<String, String>) {
    let mut function = body.parent();
    while let Some(f) = function.filter(|f| f.kind_name() != "function_definition") {
        function = f.parent();
    }
    let mut declarator = function.and_then(|f| f.child_by_field_name("declarator"));
    while let Some(d) = declarator.filter(|d| d.kind_name() != "function_declarator") {
        declarator = d.child_by_field_name("declarator");
    }
    let Some(params) = declarator.and_then(|d| d.child_by_field_name("parameters")) else {
        return;
    };
    for p in children(params) {
        if p.kind_name() != "parameter_declaration" {
            continue;
        }
        let Some(ty) = p
            .child_by_field_name("type")
            .filter(|t| matches!(t.kind_name(), "type_identifier" | "qualified_identifier"))
        else {
            continue;
        };
        let text = read_text(ty, source);
        let type_name = text.rsplit("::").next().unwrap_or("").trim().to_string();
        let Some(var) = p
            .child_by_field_name("declarator")
            .and_then(|d| super::engine_declarator::cpp_declarator_name(d, source))
        else {
            continue;
        };
        if !var.is_empty()
            && type_name.chars().next().is_some_and(char::is_uppercase)
            && !table.contains_key(&var)
        {
            table.insert(var, type_name);
        }
    }
}
/// `_cpp_field_types` (Graphify 0.9.101, #3215): `field -> Class` from the
/// class and struct member declarations of the file; a field name declared
/// with two types maps to `""`, ambiguous.
pub fn cpp_field_types(root: Node<'_>, source: &[u8], table: &mut BTreeMap<String, String>) {
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if n.kind_name() == "field_declaration"
            && let Some(ty) = n
                .child_by_field_name("type")
                .filter(|t| matches!(t.kind_name(), "type_identifier" | "qualified_identifier"))
        {
            let text = read_text(ty, source);
            let type_name = text.rsplit("::").next().unwrap_or("").trim().to_string();
            if let Some(var) = n
                .child_by_field_name("declarator")
                .and_then(|d| super::engine_declarator::cpp_declarator_name(d, source))
                .filter(|v| !v.is_empty())
                && type_name.chars().next().is_some_and(char::is_uppercase)
            {
                let kept = match table.get(&var) {
                    Some(previous) if *previous != type_name => String::new(),
                    _ => type_name,
                };
                table.insert(var, kept);
            }
        }
        stack.extend(children(n));
    }
}
/// `_cpp_qualified_name` (Graphify 0.9.101): the literal enclosing
/// namespace and type identity of a declaration; an anonymous scope makes it
/// unknown (`""`).
pub fn cpp_qualified_name(node: Node<'_>, name: &str, source: &[u8]) -> String {
    let mut parents = vec![];
    let mut parent = node.parent();
    while let Some(p) = parent {
        if matches!(
            p.kind_name(),
            "namespace_definition" | "class_specifier" | "struct_specifier"
        ) {
            let Some(part) = p.child_by_field_name("name") else {
                return String::new();
            };
            parents.push(read_text(part, source));
        }
        parent = p.parent();
    }
    parents.reverse();
    parents.push(name.to_string());
    parents.join("::")
}
pub fn cpp_local_var_types(body: Node<'_>, source: &[u8], table: &mut BTreeMap<String, String>) {
    let mut stack = vec![body];
    while let Some(n) = stack.pop() {
        if matches!(n.kind_name(), "function_definition" | "lambda_expression") && n != body {
            continue;
        }
        if n.kind_name() == "declaration"
            && let Some(type_node) = n
                .child_by_field_name("type")
                .filter(|t| matches!(t.kind_name(), "type_identifier" | "qualified_identifier"))
        {
            let name = read_text(type_node, source)
                .rsplit("::")
                .next()
                .unwrap_or("")
                .trim_matches(crate::dedup_strings::whitespace)
                .to_owned();
            let declarators: Vec<_> = children(n)
                .into_iter()
                .filter(|c| {
                    matches!(
                        c.kind_name(),
                        "identifier"
                            | "pointer_declarator"
                            | "reference_declarator"
                            | "init_declarator"
                    )
                })
                .collect();
            if name.chars().next().is_some_and(char::is_uppercase)
                && declarators.len() == 1
                && let Some(var) =
                    super::engine_declarator::cpp_declarator_name(declarators[0], source)
                        .filter(|s| !s.is_empty())
            {
                table.entry(var).or_insert(name);
            }
        }
        stack.extend(children(n));
    }
}
pub fn swift_local_var_types(
    body: Node<'_>,
    source: &[u8],
    table: &mut BTreeMap<String, String>,
    mut factory: Option<&mut BTreeMap<String, (String, String)>>,
) {
    let mut stack = vec![body];
    while let Some(n) = stack.pop() {
        if n.kind_name() == "function_declaration" && n != body {
            continue;
        }
        if n.kind_name() == "property_declaration" {
            let mut prop_type = None;
            let mut factory_bind = None;
            for c in children(n) {
                if c.kind_name() == "call_expression" {
                    prop_type = swift_constructor_type(c, source);
                    if prop_type.is_none() {
                        factory_bind = swift_factory_call(c, source)
                    }
                    break;
                }
                if c.kind_name() == "navigation_expression" {
                    if let Some(head) = c.child(0).filter(|n| n.kind_name() == "simple_identifier")
                    {
                        let text = read_text(head, source);
                        if text.chars().next().is_some_and(char::is_uppercase) {
                            prop_type = Some(text);
                        }
                    }
                    break;
                }
            }
            if let Some(name) = swift_property_name(n, source).filter(|s| !s.is_empty())
                && !table.contains_key(&name)
            {
                if let Some(t) = prop_type.filter(|s| !s.is_empty()) {
                    table.insert(name, t);
                } else if let (Some(value), Some(factory)) = (factory_bind, factory.as_deref_mut())
                {
                    factory.entry(name).or_insert(value);
                }
            }
        }
        stack.extend(children(n));
    }
}
pub fn csharp_bare_call_name(node: Node<'_>, source: &[u8]) -> String {
    read_text(
        if node.kind_name() == "generic_name" {
            first_child(node, &["identifier"]).unwrap_or(node)
        } else {
            node
        },
        source,
    )
}
pub fn read_csharp_type_name(
    node: Option<Node<'_>>,
    source: &[u8],
) -> Option<(String, bool, String)> {
    let n = node?;
    match n.kind_name() {
        "identifier" | "predefined_type" => {
            return Some((read_text(n, source), false, String::new()));
        }
        "qualified_name" => {
            let raw = read_text(n, source);
            let (prefix, tail) = raw.rsplit_once('.').unwrap_or(("", &raw));
            return Some((
                tail.split('<').next().unwrap_or("").into(),
                true,
                prefix.into(),
            ));
        }
        "generic_name" => {
            if let Some(name) = n.child_by_field_name("name") {
                let qualified = name.kind_name() == "qualified_name";
                let raw = read_text(name, source);
                let (prefix, tail) = raw.rsplit_once('.').unwrap_or(("", &raw));
                return Some((
                    tail.into(),
                    qualified,
                    if qualified {
                        prefix.into()
                    } else {
                        String::new()
                    },
                ));
            }
        }
        _ => {}
    }
    named(n)
        .into_iter()
        .find_map(|c| read_csharp_type_name(Some(c), source))
}
/// `_csharp_receiver_type_name`: a C# declared type as a receiver type name.
/// Predefined primitives (`int`, `string`) and `dynamic` own no definition in
/// the corpus, but they are still returned: an extension method (`this
/// string`) dispatches on exactly that name (Graphify 0.9.105, #4828), and
/// `_Pair` or `pair` are valid class names (0.9.108, #5174). `var` carries no
/// name.
pub fn csharp_receiver_type_name(node: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    let (name, qualified, prefix) = read_csharp_type_name(node, source)?;
    // A qualified type keeps its qualifier (`Outer.Inner`), resolved against
    // the owner chain (Graphify 0.9.110, #5185).
    let name = if qualified && !prefix.is_empty() {
        format!("{prefix}.{name}")
    } else {
        name
    };
    (!name.is_empty()).then_some(name)
}
/// `_csharp_element_type_name` (0.9.83, #4246): the element type of a C#
/// `T[]` / `List<T>` / `IList<T>` / `IReadOnlyList<T>`, so `xs[i].M()` reads
/// a `T`. A jagged array, a nested collection, a type parameter or any other
/// indexer names no single element class.
pub fn csharp_element_type_name(type_node: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    const LISTS: [&str; 3] = ["List", "IList", "IReadOnlyList"];
    let node = type_node?;
    let elem = match node.kind_name() {
        "array_type" => node.child_by_field_name("type"),
        "generic_name" => {
            let (name, _, _) = read_csharp_type_name(Some(node), source)?;
            if !LISTS.contains(&name.as_str()) {
                return None;
            }
            let args = first_child(node, &["type_argument_list"])
                .map(named)
                .unwrap_or_default();
            if args.len() == 1 { Some(args[0]) } else { None }
        }
        _ => return None,
    };
    let elem = elem.filter(|e| {
        matches!(
            e.kind_name(),
            "identifier" | "qualified_name" | "generic_name"
        )
    })?;
    let name = csharp_receiver_type_name(Some(elem), source)?;
    if LISTS.contains(&name.as_str())
        || csharp_type_parameters_in_scope(node, source).contains(&name)
    {
        return None;
    }
    Some(name)
}
const CSHARP_LOOP_SEQUENCES: &[&str] = &[
    "List",
    "IList",
    "IReadOnlyList",
    "IEnumerable",
    "ICollection",
    "IReadOnlyCollection",
    "HashSet",
    "ISet",
    "SortedSet",
    "Queue",
    "Stack",
    "LinkedList",
];
const CSHARP_LOOP_DICTIONARIES: &[&str] = &[
    "Dictionary",
    "IDictionary",
    "IReadOnlyDictionary",
    "SortedDictionary",
    "SortedList",
    "ConcurrentDictionary",
];
/// `_csharp_loop_element_types` (0.9.90): what a `foreach` over a field or
/// property of this type yields, by iterated suffix: `""` for `T[]` or a
/// sequence of T, `.Keys`/`.Values` for a dictionary's keys and values.
/// Iterating a dictionary itself (`KeyValuePair`), nested collections, type
/// parameters and primitives are left out.
pub fn csharp_loop_element_types(
    type_node: Option<Node<'_>>,
    source: &[u8],
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(node) = type_node else { return out };
    let (args, suffixes): (Vec<Option<Node<'_>>>, &[&str]) = match node.kind_name() {
        "array_type" => (vec![node.child_by_field_name("type")], &[""]),
        "generic_name" => {
            let info = read_csharp_type_name(Some(node), source);
            let args = first_child(node, &["type_argument_list"])
                .map(named)
                .unwrap_or_default()
                .into_iter()
                .map(Some)
                .collect::<Vec<_>>();
            let name = info.map(|(name, _, _)| name).unwrap_or_default();
            if CSHARP_LOOP_SEQUENCES.contains(&name.as_str()) && args.len() == 1 {
                (args, &[""])
            } else if CSHARP_LOOP_DICTIONARIES.contains(&name.as_str()) && args.len() == 2 {
                (args, &[".Keys", ".Values"])
            } else {
                return out;
            }
        }
        _ => return out,
    };
    let params = csharp_type_parameters_in_scope(node, source);
    for (suffix, arg) in suffixes.iter().zip(args) {
        let Some(arg) = arg.filter(|a| {
            matches!(
                a.kind_name(),
                "identifier" | "qualified_name" | "generic_name"
            )
        }) else {
            continue;
        };
        if let Some(name) = csharp_receiver_type_name(Some(arg), source).filter(|name| {
            !params.contains(name)
                && !CSHARP_LOOP_SEQUENCES.contains(&name.as_str())
                && !CSHARP_LOOP_DICTIONARIES.contains(&name.as_str())
        }) {
            out.insert(suffix.to_string(), name);
        }
    }
    out
}
/// `_csharp_loop_source`: `(field, suffix)` for a `foreach` over `f`,
/// `this.f`, `f.Values` or `f.Keys`; None for anything else.
pub fn csharp_loop_source(expr: Option<Node<'_>>, source: &[u8]) -> Option<(String, String)> {
    let expr = expr?;
    if expr.kind_name() == "identifier" {
        return Some((read_text(expr, source), String::new()));
    }
    if expr.kind_name() != "member_access_expression" {
        return None;
    }
    let inner = expr.child_by_field_name("expression")?;
    let name = expr
        .child_by_field_name("name")
        .filter(|n| n.kind_name() == "identifier")?;
    let member = read_text(name, source);
    if matches!(inner.kind_name(), "this" | "this_expression") {
        return Some((member, String::new()));
    }
    if matches!(member.as_str(), "Values" | "Keys")
        && let Some((root, suffix)) = csharp_loop_source(Some(inner), source)
        && suffix.is_empty()
    {
        return Some((root, format!(".{member}")));
    }
    None
}
/// `_csharp_return_info` (0.9.87, #4266): `[return type, type-parameter
/// count]` of a C# method. The return type is the class a receiver of that
/// type would carry, `"#i"` for the method's own i-th type parameter, or null
/// when no class can be named.
pub fn csharp_return_info(method: Node<'_>, source: &[u8]) -> serde_json::Value {
    let params: Vec<String> = method
        .child_by_field_name("type_parameters")
        .map(named)
        .unwrap_or_default()
        .into_iter()
        .map(|p| {
            p.child_by_field_name("name")
                .map(|n| read_text(n, source))
                .unwrap_or_default()
        })
        .collect();
    let returns = method.child_by_field_name("returns");
    let mut ret = csharp_receiver_type_name(returns, source);
    let own = ret
        .as_ref()
        .and_then(|r| params.iter().position(|p| p == r))
        .filter(|_| returns.is_some_and(|t| t.kind_name() == "identifier"));
    if let Some(index) = own {
        ret = Some(format!("#{index}"));
    } else if ret.as_ref().is_some_and(|r| {
        params.contains(r) || csharp_type_parameters_in_scope(method, source).contains(r)
    }) {
        ret = None;
    }
    serde_json::json!([ret, params.len()])
}
/// What a C# receiver name is bound to in one scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CsharpBinding {
    Type(String),
    /// `var v = R.M<A>()` (0.9.87, #4266): receiver (an identifier, `this` or
    /// empty for an unqualified call), method and type arguments; the
    /// variable is typed cross-file from M's declared return type.
    Call(String, String, Vec<Option<String>>),
    /// `var a = T.P` (Graphify 0.9.115, #5376): receiver and member; the
    /// variable is typed cross-file from P's declared type.
    Member(String, String),
}
/// `_csharp_identifier_path` (Graphify 0.9.121, #5473): `["A", "B", "C"]`
/// for a C# expression written `A.B.C`. Only plain identifiers joined by `.`
/// qualify: a call, an index, `this`, a generic name or `global::` is not a
/// name the type resolver can read.
pub fn csharp_identifier_path(node: Option<Node<'_>>, source: &[u8]) -> Option<Vec<String>> {
    let mut parts = vec![];
    let mut node = node;
    while let Some(n) = node.filter(|n| n.kind_name() == "member_access_expression") {
        let name = n
            .child_by_field_name("name")
            .filter(|x| x.kind_name() == "identifier")?;
        parts.push(read_text(name, source));
        node = n.child_by_field_name("expression");
    }
    let head = node.filter(|n| n.kind_name() == "identifier")?;
    parts.push(read_text(head, source));
    parts.reverse();
    Some(parts)
}
/// `_csharp_deferred_member` (Graphify 0.9.115, #5376): the deferred binding
/// of `var x = T.P`, or of a qualified `N.T.P` whose receiver is a dotted
/// chain of identifiers, kept dotted (`"N.T"`) for the call site to resolve
/// as a type path (Graphify 0.9.121, #5473).
pub fn csharp_deferred_member(access: Node<'_>, source: &[u8]) -> Option<CsharpBinding> {
    let name = access
        .child_by_field_name("name")
        .filter(|n| n.kind_name() == "identifier")?;
    let path = csharp_identifier_path(access.child_by_field_name("expression"), source)
        .filter(|p| !p.is_empty())?;
    Some(CsharpBinding::Member(
        path.join("."),
        read_text(name, source),
    ))
}
/// `_csharp_receiver_is_declared` (Graphify 0.9.115): whether `name` is a
/// local, parameter, field or property at `call_byte`, typed or not.
pub fn csharp_receiver_is_declared(
    table: Option<&CsharpReceiverTable>,
    name: &str,
    call_byte: i64,
) -> bool {
    let Some(table) = table else {
        return false;
    };
    table.fields.contains_key(name)
        || table
            .bindings
            .get(name)
            .into_iter()
            .flatten()
            .any(|(start, end, _)| *start as i64 <= call_byte && call_byte < *end as i64)
}
/// `_csharp_deferred_call` (0.9.87, #4266): the deferred binding of
/// `var x = R.M<A>(...)`, or None for any other call shape.
pub fn csharp_deferred_call(invocation: Node<'_>, source: &[u8]) -> Option<CsharpBinding> {
    let mut function = invocation.child_by_field_name("function");
    let mut receiver = String::new();
    if let Some(access) = function.filter(|f| f.kind_name() == "member_access_expression") {
        let inner = access.child_by_field_name("expression");
        function = access.child_by_field_name("name");
        match inner {
            Some(i) if matches!(i.kind_name(), "this" | "this_expression") => {
                receiver = "this".into()
            }
            Some(i) if i.kind_name() == "identifier" => receiver = read_text(i, source),
            _ => return None,
        }
    }
    let function = function.filter(|f| matches!(f.kind_name(), "identifier" | "generic_name"))?;
    let mut args = vec![];
    let name = if function.kind_name() == "generic_name" {
        if let Some(list) = first_child(function, &["type_argument_list"]) {
            args.extend(
                named(list)
                    .into_iter()
                    .map(|arg| csharp_receiver_type_name(Some(arg), source)),
            );
        }
        first_child(function, &["identifier"])
    } else {
        Some(function)
    }?;
    Some(CsharpBinding::Call(receiver, read_text(name, source), args))
}
pub type ScopedBindings = BTreeMap<String, Vec<(usize, usize, Option<CsharpBinding>)>>;
/// Scoped bindings, and the base scope of class fields and properties,
/// shared by every scope of the class: a field a local re-types is poisoned:
/// it types nothing, but the name is still declared (Graphify 0.9.108,
/// #5174).
pub struct CsharpReceiverTable {
    bindings: ScopedBindings,
    poisoned: BTreeSet<String>,
    fields: std::rc::Rc<BTreeMap<String, String>>,
}
/// `_csharp_initializer_values` (Graphify 0.9.133, #6262): the `= value`
/// expressions of a field, property or event declaration, one per declarator.
/// A property's `=> F()` is an accessor body, not an initializer.
pub fn csharp_initializer_values(node: Node<'_>) -> Vec<Node<'_>> {
    if node.kind_name() == "property_declaration" {
        return node
            .child_by_field_name("value")
            .filter(|value| value.kind_name() != "arrow_expression_clause")
            .into_iter()
            .collect();
    }
    children(node)
        .into_iter()
        .filter(|c| c.kind_name() == "variable_declaration")
        .flat_map(children)
        .filter(|c| c.kind_name() == "variable_declarator")
        .filter_map(|declarator| {
            children(declarator)
                .into_iter()
                .skip_while(|c| c.kind_name() != "=")
                .find(|c| c.is_named() && c.kind_name() != "comment")
        })
        .collect()
}
/// `method` may also be the value of a field, property or event initializer:
/// a scope of its own with no parameters (Graphify 0.9.133, #6262).
pub fn csharp_method_receiver_types(
    method: Node<'_>,
    source: &[u8],
    class_fields: &std::rc::Rc<BTreeMap<String, String>>,
) -> CsharpReceiverTable {
    let fields: &BTreeMap<String, String> = class_fields;
    struct Bindings<'a> {
        bindings: ScopedBindings,
        poisoned: BTreeSet<String>,
        fields: &'a BTreeMap<String, String>,
    }
    impl Bindings<'_> {
        /// `name[]` carries the element type for `name[i].M()` (#4246); every
        /// binding shadows it too, so an untyped local still hides a field's.
        /// With `poison`, a disagreeing field of the name is dropped for the
        /// whole scope; a lambda's parameter hides it inside the lambda only
        /// (Graphify 0.9.133, #6262).
        fn bind(
            &mut self,
            name: String,
            type_name: Option<CsharpBinding>,
            scope: Node<'_>,
            elem: Option<String>,
            poison: bool,
        ) {
            if name.is_empty() {
                return;
            }
            let element = format!("{name}[]");
            for (key, value) in [(name, type_name), (element, elem.map(CsharpBinding::Type))] {
                if poison
                    && self
                        .fields
                        .get(&key)
                        .is_some_and(|t| value.as_ref() != Some(&CsharpBinding::Type(t.clone())))
                {
                    self.poisoned.insert(key.clone());
                }
                self.bindings.entry(key).or_default().push((
                    scope.start_byte(),
                    scope.end_byte(),
                    value,
                ));
            }
        }
        fn parameter(&mut self, n: Node<'_>, scope: Node<'_>, source: &[u8], poison: bool) {
            if let Some(name) = n.child_by_field_name("name") {
                let ty = n.child_by_field_name("type");
                self.bind(
                    read_text(name, source),
                    csharp_receiver_type_name(ty, source).map(CsharpBinding::Type),
                    scope,
                    csharp_element_type_name(ty, source),
                    poison,
                );
            }
        }
    }
    let is_initializer = !method.kind_name().ends_with("_declaration");
    let poison = !is_initializer;
    let mut out = Bindings {
        bindings: BTreeMap::new(),
        poisoned: BTreeSet::new(),
        fields,
    };
    // `foreach (var x in field)` loops, typed once every local is bound, so a
    // local or parameter shadowing the field is seen wherever it is declared
    // (0.9.90): (loop variable, field, suffix, foreach node).
    let mut pending_loops = vec![];
    // An initializer value can itself be a lambda, whose body and parameters
    // are not a method's: the walk below binds them.
    let own = |field: &str| {
        method
            .child_by_field_name(field)
            .filter(|_| !is_initializer)
    };
    let body = own("body");
    let param_scope = body.unwrap_or(method);
    if let Some(params) = own("parameters") {
        for p in children(params)
            .into_iter()
            .filter(|p| p.kind_name() == "parameter")
        {
            out.parameter(p, param_scope, source, poison)
        }
    }
    let mut stack: Vec<_> = if is_initializer {
        vec![(method, method)]
    } else if let Some(body) = body {
        children(body)
            .into_iter()
            .map(|c| (c, param_scope))
            .collect()
    } else {
        // A property or indexer: its accessor bodies and `=> F()` share the
        // declaration's scope; an `= F()` initializer is a scope of its own.
        own("accessors")
            .into_iter()
            .chain(own("value").filter(|v| v.kind_name() == "arrow_expression_clause"))
            .map(|part| (part, param_scope))
            .collect()
    };
    while let Some((n, scope)) = stack.pop() {
        if matches!(
            n.kind_name(),
            "class_declaration"
                | "struct_declaration"
                | "interface_declaration"
                | "record_declaration"
                | "enum_declaration"
        ) {
            continue;
        }
        match n.kind_name() {
            "lambda_expression" | "anonymous_method_expression" => {
                if let Some(params) = n.child_by_field_name("parameters") {
                    if params.kind_name() == "implicit_parameter" {
                        out.bind(read_text(params, source), None, n, None, false)
                    } else {
                        for p in children(params) {
                            if p.kind_name() == "parameter" {
                                out.parameter(p, n, source, false)
                            } else if p.kind_name() == "implicit_parameter" {
                                out.bind(read_text(p, source), None, n, None, false)
                            }
                        }
                    }
                }
            }
            "local_function_statement" => {
                if let Some(params) = n.child_by_field_name("parameters") {
                    for p in children(params)
                        .into_iter()
                        .filter(|p| p.kind_name() == "parameter")
                    {
                        out.parameter(p, n, source, poison)
                    }
                }
            }
            "local_declaration_statement" => {
                if let Some(vd) = first_child(n, &["variable_declaration"]) {
                    let declared =
                        csharp_receiver_type_name(vd.child_by_field_name("type"), source);
                    let declared_elem =
                        csharp_element_type_name(vd.child_by_field_name("type"), source);
                    for decl in children(vd)
                        .into_iter()
                        .filter(|c| c.kind_name() == "variable_declarator")
                    {
                        let Some(name) = decl
                            .child_by_field_name("name")
                            .or_else(|| first_child(decl, &["identifier"]))
                        else {
                            continue;
                        };
                        // `var v = new T()` recovers T from the object creation;
                        // `var v = R.M<A>()` is typed cross-file from M's
                        // declared return type (#4266).
                        let type_name = match &declared {
                            Some(declared) => Some(CsharpBinding::Type(declared.clone())),
                            None => children(decl)
                                .into_iter()
                                .find_map(|g| match g.kind_name() {
                                    "object_creation_expression" => Some(
                                        csharp_receiver_type_name(
                                            g.child_by_field_name("type"),
                                            source,
                                        )
                                        .map(CsharpBinding::Type),
                                    ),
                                    "invocation_expression" => {
                                        Some(csharp_deferred_call(g, source))
                                    }
                                    // `var a = T.P`, typed cross-file from P's
                                    // declared type (0.9.115, #5376).
                                    "member_access_expression" => {
                                        Some(csharp_deferred_member(g, source))
                                    }
                                    _ => None,
                                })
                                .flatten(),
                        };
                        out.bind(
                            read_text(name, source),
                            type_name,
                            scope,
                            declared_elem.clone(),
                            poison,
                        );
                    }
                }
            }
            "foreach_statement" => {
                // The loop variable is visible inside the loop: its explicit
                // type, or for `var` the element type of the field or
                // property it iterates (typed after the walk).
                if let Some(left) = n
                    .child_by_field_name("left")
                    .filter(|l| l.kind_name() == "identifier")
                {
                    let loop_type =
                        csharp_receiver_type_name(n.child_by_field_name("type"), source);
                    let loop_source = if loop_type.is_some() {
                        None
                    } else {
                        csharp_loop_source(n.child_by_field_name("right"), source)
                    };
                    match loop_source {
                        Some((field, suffix)) => {
                            pending_loops.push((read_text(left, source), field, suffix, n))
                        }
                        None => out.bind(
                            read_text(left, source),
                            loop_type.map(CsharpBinding::Type),
                            n,
                            None,
                            poison,
                        ),
                    }
                }
            }
            "declaration_expression" | "declaration_pattern" => {
                if let Some(name) = n
                    .child_by_field_name("name")
                    .filter(|n| n.kind_name() == "identifier")
                {
                    out.bind(
                        read_text(name, source),
                        csharp_receiver_type_name(n.child_by_field_name("type"), source)
                            .map(CsharpBinding::Type),
                        scope,
                        None,
                        true,
                    )
                }
            }
            _ => {}
        }
        let child_scope = if matches!(
            n.kind_name(),
            "block"
                | "lambda_expression"
                | "anonymous_method_expression"
                | "local_function_statement"
        ) {
            n
        } else {
            scope
        };
        stack.extend(children(n).into_iter().map(|c| (c, child_scope)));
    }
    for (name, field, suffix, node) in pending_loops {
        // `this.field` is never the local or parameter of that name.
        let over = node
            .child_by_field_name("right")
            .map(|right| read_text(right, source))
            .unwrap_or_default();
        let through_this = over.strip_prefix("this").is_some_and(|rest| {
            !rest
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        });
        let shadowed = !through_this
            && out.bindings.get(&field).is_some_and(|scopes| {
                scopes
                    .iter()
                    .any(|(start, end, _)| *start <= node.start_byte() && node.start_byte() < *end)
            });
        let ty = if shadowed {
            None
        } else {
            fields
                .get(&format!("{field}{suffix}{{}}"))
                .cloned()
                .map(CsharpBinding::Type)
        };
        out.bind(name, ty, node, None, poison);
    }
    let Bindings {
        mut bindings,
        poisoned,
        ..
    } = out;
    bindings.retain(|name, _| !poisoned.contains(name));
    CsharpReceiverTable {
        bindings,
        poisoned,
        fields: class_fields.clone(),
    }
}
/// The type of receiver `name` at `call_byte`; a negative offset asks for the
/// field itself (`this.x`), whatever local or parameter shares its name
/// (Graphify 0.9.133, #6262).
pub fn csharp_scoped_receiver_type(
    table: Option<&CsharpReceiverTable>,
    name: Option<&str>,
    call_byte: i64,
) -> Option<CsharpBinding> {
    let table = table?;
    let name = name.filter(|s| !s.is_empty())?;
    let field = || table.fields.get(name).cloned().map(CsharpBinding::Type);
    if call_byte < 0 {
        return field();
    }
    let candidates: Vec<_> = table
        .bindings
        .get(name)
        .into_iter()
        .flatten()
        .filter(|(start, end, _)| *start as i64 <= call_byte && call_byte < *end as i64)
        .collect();
    let Some(inner) = candidates.iter().map(|(start, end, _)| end - start).min() else {
        return field().filter(|_| !table.poisoned.contains(name));
    };
    let mut winners = candidates
        .iter()
        .filter(|(start, end, _)| end - start == inner);
    let winner = winners.next()?;
    if winners.next().is_some() {
        None
    } else {
        winner.2.clone()
    }
}
/// TS class field types by `(class name, static)`: name -> type.
pub type TsFieldTable = BTreeMap<(String, bool), BTreeMap<String, String>>;
/// `const x = Factory.make()` receivers by name: (factory type, method).
pub type TsFactoryPending = BTreeMap<String, (String, String)>;
/// `ts_type_table`: also, `const x = Factory.make()` names no local type,
/// so it binds nothing here; it is recorded into `factory_pending` (name ->
/// (factory type, method name)) for the corpus-side pass to resolve against
/// `make`'s return type (Graphify 0.9.129, #5889). Only the exact depth-1
/// shape `Ident.method(...)` with an uppercase `Ident` is taken.
pub fn ts_receiver_type_table(
    root: Node<'_>,
    source: &[u8],
    table: &mut BTreeMap<String, String>,
    mut field_table: Option<&mut TsFieldTable>,
    mut factory_pending: Option<&mut TsFactoryPending>,
) {
    // `: T`: only a single type_identifier names a class.
    let bare = |ann: Node<'_>| {
        let names = named(ann);
        (names.len() == 1 && names[0].kind_name() == "type_identifier")
            .then(|| read_text(names[0], source))
    };
    // `: T | undefined` / `: T | null`: an optional field still holds a T.
    let optional = |ann: Node<'_>| {
        let unions = named(ann);
        if unions.len() != 1 || unions[0].kind_name() != "union_type" {
            return None;
        }
        let members = named(unions[0]);
        let idents = members
            .iter()
            .filter(|c| c.kind_name() == "type_identifier")
            .collect::<Vec<_>>();
        let empties = members
            .iter()
            .filter(|c| matches!(read_text(**c, source).as_str(), "undefined" | "null"))
            .count();
        (idents.len() == 1 && idents.len() + empties == members.len())
            .then(|| read_text(*idents[0], source))
    };
    // `class Foo { .. }` -> Foo; an unnamed class expression -> None.
    let class_name = |body: Option<Node<'_>>| {
        body.filter(|b| b.kind_name() == "class_body")
            .and_then(|b| b.parent())
            .and_then(|owner| owner.child_by_field_name("name"))
            .map(|name| read_text(name, source))
    };
    let new_type = |value: Node<'_>| {
        value
            .child_by_field_name("constructor")
            .filter(|c| matches!(c.kind_name(), "identifier" | "type_identifier"))
            .map(|c| read_text(c, source))
    };
    let annotated = |ann: Node<'_>| bare(ann).or_else(|| optional(ann));
    // `this.x = ...` assignments, merged after the walk: declared fields win,
    // then constructor assignments, then other methods' as fallback evidence;
    // a conflicting assignment at a higher tier blocks the lower (0.9.92, #4473).
    type Assigned = BTreeMap<(String, bool), BTreeMap<String, BTreeSet<String>>>;
    let mut constructor_assigned: Assigned = BTreeMap::new();
    let mut method_assigned: Assigned = BTreeMap::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if let Some(fields) = field_table.as_deref_mut() {
            match n.kind_name() {
                // A class field (`protected repo: Repo`, `#root: Node = new
                // Node()`, `private logger = new Logger()`) is what
                // `this.repo.m()` reads, recorded under its own class only;
                // static fields apart (0.9.91).
                "public_field_definition" | "field_definition" => {
                    let owner = class_name(n.parent());
                    let is_static = children(n).iter().any(|c| c.kind_name() == "static");
                    if let Some(name_n) = n
                        .child_by_field_name("name")
                        .or_else(|| n.child_by_field_name("property"))
                        .filter(|name| {
                            matches!(
                                name.kind_name(),
                                "property_identifier" | "private_property_identifier"
                            )
                        })
                    {
                        let ty = match (
                            n.child_by_field_name("type"),
                            n.child_by_field_name("value"),
                        ) {
                            (Some(ann), _) => annotated(ann),
                            (None, Some(value)) if value.kind_name() == "new_expression" => {
                                new_type(value)
                            }
                            _ => None,
                        };
                        let name = read_text(name_n, source);
                        if let Some(ty) = ty.filter(|t| !t.is_empty())
                            && !name.is_empty()
                        {
                            match owner {
                                Some(owner) => {
                                    fields
                                        .entry((owner, is_static))
                                        .or_default()
                                        .entry(name)
                                        .or_insert(ty);
                                }
                                // An unnamed class has no node to key its
                                // fields by: keep the file table.
                                None => {
                                    table.entry(name).or_insert(ty);
                                }
                            }
                        }
                    }
                    stack.extend(children(n));
                    continue;
                }
                "method_definition" => {
                    let mname = n.child_by_field_name("name");
                    let owner = class_name(n.parent());
                    if let (Some(mname), Some(owner)) = (mname, owner) {
                        let method_name = read_text(mname, source);
                        let is_constructor = method_name == "constructor";
                        let is_static = children(n).iter().any(|c| c.kind_name() == "static");
                        let field_owner = (owner.clone(), is_static);
                        let accessor = children(n)
                            .into_iter()
                            .map(|c| c.kind_name())
                            .find(|k| matches!(*k, "get" | "set"));
                        if let Some(accessor) = accessor {
                            // `get repo(): Repo` / `set repo(r: Repo)` type
                            // `this.repo`, static accessors apart (0.9.92).
                            let ty = if accessor == "get" {
                                n.child_by_field_name("return_type").and_then(annotated)
                            } else {
                                n.child_by_field_name("parameters")
                                    .and_then(|ps| {
                                        named(ps).into_iter().find(|p| {
                                            matches!(
                                                p.kind_name(),
                                                "required_parameter" | "optional_parameter"
                                            )
                                        })
                                    })
                                    .and_then(|p| p.child_by_field_name("type"))
                                    .and_then(annotated)
                            };
                            if let Some(ty) = ty.filter(|t| !t.is_empty()) {
                                fields
                                    .entry(field_owner.clone())
                                    .or_default()
                                    .entry(method_name.clone())
                                    .or_insert(ty);
                            }
                        }
                        // Parameter properties are declarations and outrank
                        // assignments; typed parameters let any method infer
                        // `this.field = parameter` (0.9.92, #4473).
                        let mut typed: BTreeMap<String, String> = BTreeMap::new();
                        for p in n
                            .child_by_field_name("parameters")
                            .map(named)
                            .unwrap_or_default()
                        {
                            if !matches!(p.kind_name(), "required_parameter" | "optional_parameter")
                            {
                                continue;
                            }
                            let (Some(pat), Some(ann)) = (
                                p.child_by_field_name("pattern"),
                                p.child_by_field_name("type"),
                            ) else {
                                continue;
                            };
                            if pat.kind_name() != "identifier" {
                                continue;
                            }
                            let Some(ty) = annotated(ann).filter(|t| !t.is_empty()) else {
                                continue;
                            };
                            let pname = read_text(pat, source);
                            typed.insert(pname.clone(), ty.clone());
                            if is_constructor
                                && children(p).iter().any(|c| {
                                    matches!(c.kind_name(), "accessibility_modifier" | "readonly")
                                })
                            {
                                fields
                                    .entry((owner.clone(), false))
                                    .or_default()
                                    .entry(pname)
                                    .or_insert(ty);
                            }
                        }
                        // Field assignments anywhere in the method, nested
                        // blocks and arrows (which keep `this`) included; a
                        // plain nested function has its own `this`.
                        if let Some(body) = n.child_by_field_name("body") {
                            let mut pending = vec![body];
                            while let Some(item) = pending.pop() {
                                if item != body
                                    && matches!(
                                        item.kind_name(),
                                        "method_definition"
                                            | "function_declaration"
                                            | "function_expression"
                                            | "generator_function_declaration"
                                            | "generator_function"
                                    )
                                {
                                    continue;
                                }
                                if item.kind_name() == "assignment_expression"
                                    && let (Some(left), Some(right)) = (
                                        item.child_by_field_name("left"),
                                        item.child_by_field_name("right"),
                                    )
                                    && left.kind_name() == "member_expression"
                                    && let (Some(obj), Some(prop)) = (
                                        left.child_by_field_name("object"),
                                        left.child_by_field_name("property"),
                                    )
                                    && obj.kind_name() == "this"
                                {
                                    let field = read_text(prop, source);
                                    let ty = match right.kind_name() {
                                        "identifier" => {
                                            typed.get(&read_text(right, source)).cloned()
                                        }
                                        "new_expression" => new_type(right),
                                        _ => None,
                                    };
                                    if !field.is_empty()
                                        && let Some(ty) = ty.filter(|t| !t.is_empty())
                                    {
                                        let tier = if is_constructor {
                                            &mut constructor_assigned
                                        } else {
                                            &mut method_assigned
                                        };
                                        tier.entry(field_owner.clone())
                                            .or_default()
                                            .entry(field)
                                            .or_default()
                                            .insert(ty);
                                    }
                                }
                                pending.extend(children(item));
                            }
                        }
                    }
                    stack.extend(children(n));
                    continue;
                }
                _ => {}
            }
        }
        let binding = match n.kind_name() {
            "variable_declarator" => n
                .child_by_field_name("name")
                .filter(|n| n.kind_name() == "identifier")
                .zip(
                    n.child_by_field_name("value")
                        .filter(|n| n.kind_name() == "new_expression")
                        .and_then(|v| v.child_by_field_name("constructor"))
                        .filter(|n| matches!(n.kind_name(), "identifier" | "type_identifier")),
                )
                .map(|(n, t)| (read_text(n, source), read_text(t, source))),
            "required_parameter" | "optional_parameter" => n
                .child_by_field_name("pattern")
                .filter(|n| n.kind_name() == "identifier")
                .zip(n.child_by_field_name("type"))
                .and_then(|(pattern, ann)| Some((read_text(pattern, source), bare(ann)?))),
            // A class field (`protected repo: Repo`, `#root: Node = new
            // Node()`, `private logger = new Logger()`) is what
            // `this.repo.m()` reads (0.9.81, #4231). Static fields are read as
            // `Cls.field`, so they are skipped.
            "public_field_definition" | "field_definition" => n
                .child_by_field_name("name")
                .or_else(|| n.child_by_field_name("property"))
                .filter(|name| {
                    matches!(
                        name.kind_name(),
                        "property_identifier" | "private_property_identifier"
                    ) && !children(n).iter().any(|c| c.kind_name() == "static")
                })
                .and_then(|name| {
                    let class = match (
                        n.child_by_field_name("type"),
                        n.child_by_field_name("value"),
                    ) {
                        (Some(ann), _) => bare(ann).or_else(|| optional(ann)),
                        (None, Some(value)) if value.kind_name() == "new_expression" => value
                            .child_by_field_name("constructor")
                            .filter(|c| matches!(c.kind_name(), "identifier" | "type_identifier"))
                            .map(|c| read_text(c, source)),
                        _ => None,
                    }?;
                    Some((read_text(name, source), class))
                }),
            _ => None,
        };
        if let Some((name, t)) = binding
            && !name.is_empty()
            && !t.is_empty()
        {
            table.entry(name).or_insert(t);
        } else if n.kind_name() == "variable_declarator"
            && let Some(pending) = factory_pending.as_deref_mut()
            && let Some(name_n) = n
                .child_by_field_name("name")
                .filter(|v| v.kind_name() == "identifier")
            && let Some(function) = n
                .child_by_field_name("value")
                .filter(|v| v.kind_name() == "call_expression")
                .and_then(|v| v.child_by_field_name("function"))
                .filter(|f| f.kind_name() == "member_expression")
            && let Some(object) = function
                .child_by_field_name("object")
                .filter(|o| o.kind_name() == "identifier")
            && let Some(property) = function
                .child_by_field_name("property")
                .filter(|p| p.kind_name() == "property_identifier")
        {
            let factory = read_text(object, source);
            let name = read_text(name_n, source);
            let method = read_text(property, source);
            if factory.chars().next().is_some_and(char::is_uppercase)
                && !name.is_empty()
                && !table.contains_key(&name)
                && !pending.contains_key(&name)
                && !method.is_empty()
            {
                pending.insert(name, (factory, method));
            }
        }
        stack.extend(children(n));
    }
    if let Some(fields) = field_table {
        let mut conflicts = BTreeSet::new();
        for (class, names) in constructor_assigned {
            for (name, types) in names {
                if types.len() == 1 {
                    fields
                        .entry(class.clone())
                        .or_default()
                        .entry(name)
                        .or_insert_with(|| types.into_iter().next().unwrap());
                } else {
                    conflicts.insert((class.clone(), name));
                }
            }
        }
        for (class, names) in method_assigned {
            for (name, types) in names {
                if types.len() != 1 || conflicts.contains(&(class.clone(), name.clone())) {
                    continue;
                }
                fields
                    .entry(class.clone())
                    .or_default()
                    .entry(name)
                    .or_insert_with(|| types.into_iter().next().unwrap());
            }
        }
    }
}
/// `_ts_static_factory_returns` (Graphify 0.9.129, #5889): a TS/JS static
/// method's single returned class by (owning class name, method name),
/// read from a bare return-type annotation (`static make(): Svc`), else
/// from the body: every `new X()` directly under a `return` (through `||`,
/// `??`, `?:`, an assignment or parentheses) is a candidate, and the method
/// answers only when every candidate names the same `X`. Constructors,
/// accessors and instance methods are left out.
pub fn ts_static_factory_returns(
    root: Node<'_>,
    source: &[u8],
) -> BTreeMap<(String, String), String> {
    let bare = |ann: Node<'_>| {
        let names = named(ann);
        (names.len() == 1 && names[0].kind_name() == "type_identifier")
            .then(|| read_text(names[0], source))
    };
    // A worklist, not recursion: a generated `a || b || ...` chain is as
    // deep as it is long.
    fn unwrap_candidates(value: Option<Node<'_>>, source: &[u8], out: &mut BTreeSet<String>) {
        let mut pending = vec![value];
        while let Some(value) = pending.pop() {
            let Some(value) = value else { continue };
            match value.kind_name() {
                "parenthesized_expression" => pending.push(named(value).into_iter().next()),
                "assignment_expression" => pending.push(value.child_by_field_name("right")),
                "binary_expression" => {
                    let op = value
                        .child_by_field_name("operator")
                        .map(|o| read_text(o, source));
                    if matches!(op.as_deref(), Some("||" | "??")) {
                        pending.push(value.child_by_field_name("right"));
                        pending.push(value.child_by_field_name("left"));
                    }
                }
                "ternary_expression" => {
                    pending.push(value.child_by_field_name("alternative"));
                    pending.push(value.child_by_field_name("consequence"));
                }
                "new_expression" => {
                    if let Some(ctor) = value
                        .child_by_field_name("constructor")
                        .filter(|c| matches!(c.kind_name(), "identifier" | "type_identifier"))
                    {
                        out.insert(read_text(ctor, source));
                    }
                }
                _ => {}
            }
        }
    }
    let return_targets = |body: Node<'_>| {
        let mut found = BTreeSet::new();
        let mut pending = vec![body];
        while let Some(item) = pending.pop() {
            if matches!(
                item.kind_name(),
                "method_definition"
                    | "function_declaration"
                    | "function_expression"
                    | "arrow_function"
                    | "generator_function_declaration"
                    | "generator_function"
            ) {
                continue;
            }
            if item.kind_name() == "return_statement" {
                unwrap_candidates(named(item).into_iter().next(), source, &mut found);
            }
            pending.extend(children(item));
        }
        found
    };
    let mut returns = BTreeMap::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if n.kind_name() == "method_definition" {
            let owner = n
                .parent()
                .filter(|p| p.kind_name() == "class_body")
                .and_then(|p| p.parent());
            let owner_name = owner
                .and_then(|o| o.child_by_field_name("name"))
                .map(|o| read_text(o, source))
                .filter(|o| !o.is_empty());
            let method_name = n
                .child_by_field_name("name")
                .map(|m| read_text(m, source))
                .filter(|m| !m.is_empty());
            let kids = children(n);
            let is_static = kids.iter().any(|c| c.kind_name() == "static");
            let is_accessor = kids.iter().any(|c| matches!(c.kind_name(), "get" | "set"));
            if let (Some(owner_name), Some(method_name)) = (owner_name, method_name)
                && is_static
                && !is_accessor
                && method_name != "constructor"
            {
                let mut ty = n.child_by_field_name("return_type").and_then(bare);
                if ty.is_none()
                    && let Some(body) = n.child_by_field_name("body")
                {
                    let candidates = return_targets(body);
                    if candidates.len() == 1 {
                        ty = candidates.into_iter().next();
                    }
                }
                if let Some(ty) = ty.filter(|t| !t.is_empty()) {
                    returns.insert((owner_name, method_name), ty);
                }
            }
        }
        stack.extend(children(n));
    }
    returns
}
/// `_ts_attach_class_fields` (0.9.91): each class's field types on its node
/// as `_ts_fields` / `_ts_static_fields`. Node ids are case-folded, so a
/// class and a same-named binding are one node; classes are matched by the
/// folded name, and two classes folding together keep only the fields they
/// type alike.
pub fn ts_attach_class_fields(nodes: &mut [Value], fields: &TsFieldTable, path: &str) {
    let fold = |label: &str| {
        label
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_lowercase()
    };
    let mut by_key: BTreeMap<(String, bool), BTreeMap<String, String>> = BTreeMap::new();
    for ((class, is_static), names) in fields {
        let merged = by_key.entry((fold(class), *is_static)).or_default();
        for (name, ty) in names {
            let keep = merged.get(name).is_none_or(|t| t == ty);
            merged.insert(name.clone(), if keep { ty.clone() } else { String::new() });
        }
    }
    if by_key.is_empty() {
        return;
    }
    for node in nodes.iter_mut() {
        if node["source_file"].as_str() != Some(path) {
            continue;
        }
        let label = fold(node["label"].as_str().unwrap_or(""));
        for (is_static, attr) in [(false, "_ts_fields"), (true, "_ts_static_fields")] {
            let kept = by_key
                .get(&(label.clone(), is_static))
                .into_iter()
                .flatten()
                .filter(|(_, ty)| !ty.is_empty())
                .map(|(name, ty)| (name.clone(), Value::String(ty.clone())))
                .collect::<serde_json::Map<_, _>>();
            if !kept.is_empty() {
                node[attr] = Value::Object(kept);
            }
        }
    }
}
/// `_ts_attach_static_returns` (Graphify 0.9.133, #6274): each class's
/// static factory returns on its node as `_ts_static_returns`, `{class name:
/// {method: return type}}`, so an update that does not re-extract the class's
/// file still knows what `Svc.create()` returns. The class name is kept as
/// written: labels can fold a class with a same-named const.
pub fn ts_attach_static_returns(
    nodes: &mut [Value],
    returns: &BTreeMap<(String, String), String>,
    path: &str,
) {
    let fold = |label: &str| {
        label
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_lowercase()
    };
    let mut by_class: BTreeMap<String, serde_json::Map<String, Value>> = BTreeMap::new();
    for ((class, method), ret) in returns {
        by_class
            .entry(fold(class))
            .or_default()
            .entry(class.clone())
            .or_insert_with(|| json!({}))[method] = json!(ret);
    }
    if by_class.is_empty() {
        return;
    }
    for node in nodes.iter_mut() {
        if node["source_file"].as_str() != Some(path)
            || !super::resolution::is_type_like_definition(node)
        {
            continue;
        }
        if let Some(found) = by_class.get(&fold(node["label"].as_str().unwrap_or(""))) {
            node["_ts_static_returns"] = Value::Object(found.clone());
        }
    }
}
const TS_FUNCTION_NODES: &[&str] = &[
    "arrow_function",
    "method_definition",
    "function_declaration",
    "function_expression",
    "generator_function_declaration",
    "generator_function",
];
/// `_ts_in_static_method`: whether `node` runs in a `static` method, where
/// `this` is the class. Arrow functions keep the enclosing `this`.
/// `_ts_this_owner_is_class_method` (Graphify 0.9.132, #6056): whether
/// `node`'s lexical `this` belongs to a class method, not to an object
/// literal's method or a plain function (arrows are transparent).
pub fn ts_this_owner_is_class_method(node: Node<'_>) -> bool {
    let mut current = Some(node);
    while let Some(n) = current {
        if n.kind_name() == "method_definition" {
            return n.parent().is_some_and(|p| p.kind_name() == "class_body");
        }
        if TS_FUNCTION_NODES.contains(&n.kind_name()) && n.kind_name() != "arrow_function" {
            return false;
        }
        current = n.parent();
    }
    false
}
pub fn ts_in_static_method(node: Node<'_>) -> bool {
    let mut current = Some(node);
    while let Some(n) = current {
        if n.kind_name() == "method_definition" {
            return children(n).iter().any(|c| c.kind_name() == "static");
        }
        if TS_FUNCTION_NODES.contains(&n.kind_name()) && n.kind_name() != "arrow_function" {
            return false;
        }
        current = n.parent();
    }
    false
}
/// `_ts_field_destructured_from_this`: the `this` field `name` was
/// destructured from (`const { creator } = this`, `const { creator: c } =
/// this`) in the function around the call, or around an arrow function
/// holding it; the search stops at the first function binding its own `this`.
pub fn ts_field_destructured_from_this(
    ident: Node<'_>,
    name: &str,
    source: &[u8],
) -> Option<String> {
    let mut current = ident.parent();
    while let Some(node) = current {
        if TS_FUNCTION_NODES.contains(&node.kind_name()) {
            let mut stack = node
                .child_by_field_name("body")
                .into_iter()
                .collect::<Vec<_>>();
            while let Some(n) = stack.pop() {
                if n.kind_name() == "variable_declarator"
                    && let (Some(pattern), Some(value)) = (
                        n.child_by_field_name("name"),
                        n.child_by_field_name("value"),
                    )
                    && pattern.kind_name() == "object_pattern"
                    && value.kind_name() == "this"
                {
                    for p in named(pattern) {
                        if p.kind_name() == "shorthand_property_identifier_pattern"
                            && read_text(p, source) == name
                        {
                            return Some(name.to_string());
                        }
                        if p.kind_name() == "pair_pattern"
                            && let (Some(key), Some(val)) =
                                (p.child_by_field_name("key"), p.child_by_field_name("value"))
                            && val.kind_name() == "identifier"
                            && read_text(val, source) == name
                        {
                            return Some(read_text(key, source));
                        }
                    }
                }
                stack.extend(
                    children(n)
                        .into_iter()
                        .filter(|c| !TS_FUNCTION_NODES.contains(&c.kind_name())),
                );
            }
            if node.kind_name() != "arrow_function" {
                return None;
            }
        }
        current = node.parent();
    }
    None
}
/// `_ts_mark_public_twins` (0.9.87, #4298): a class's `foo` and `#foo` share
/// one member node (ids drop `#`). The node is marked `_ts_public_twin` only
/// when the class declares both, so a `c.foo()` call may reach it; with
/// `#foo` alone the public `foo` comes from somewhere else.
pub fn ts_mark_public_twins(
    root: Node<'_>,
    source: &[u8],
    nodes: &mut [serde_json::Value],
    edges: &[serde_json::Value],
) {
    let mut shared: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if n.kind_name() == "class_body"
            && let Some(parent) = n.parent()
        {
            let class = parent.child_by_field_name("name");
            let (mut public, mut private) = (BTreeSet::new(), BTreeSet::new());
            for member in named(n) {
                if !matches!(
                    member.kind_name(),
                    "method_definition" | "public_field_definition" | "field_definition"
                ) {
                    continue;
                }
                let Some(name) = member
                    .child_by_field_name("name")
                    .or_else(|| member.child_by_field_name("property"))
                else {
                    continue;
                };
                let text = read_text(name, source);
                match name.kind_name() {
                    "private_property_identifier" => {
                        private.insert(text.trim_start_matches('#').to_string());
                    }
                    "property_identifier" => {
                        public.insert(text);
                    }
                    _ => {}
                }
            }
            let both: BTreeSet<String> = public.intersection(&private).cloned().collect();
            if let Some(class) = class
                && !both.is_empty()
            {
                shared
                    .entry(read_text(class, source))
                    .or_default()
                    .extend(both);
            }
        }
        stack.extend(children(n));
    }
    if shared.is_empty() {
        return;
    }
    let labels: BTreeMap<&str, &str> = nodes
        .iter()
        .filter_map(|n| Some((n["id"].as_str()?, n["label"].as_str().unwrap_or(""))))
        .collect();
    let marked: BTreeSet<String> = edges
        .iter()
        .filter(|e| e["relation"] == "method")
        .filter_map(|e| {
            let target = e["target"].as_str()?;
            let source_label = labels.get(e["source"].as_str()?).copied().unwrap_or("");
            let member = labels
                .get(target)
                .copied()
                .unwrap_or("")
                .trim_matches(['(', ')'])
                .trim_start_matches('.')
                .trim_start_matches('#');
            shared
                .get(source_label)
                .is_some_and(|names| names.contains(member))
                .then(|| target.to_string())
        })
        .collect();
    for n in nodes {
        if n["id"].as_str().is_some_and(|id| marked.contains(id)) {
            n["_ts_public_twin"] = serde_json::json!(true);
        }
    }
}
/// `_js_value_is_require` (0.9.94, #4621): a literal `require(...)` call (or
/// `require(...).x`). A `const X = require('./m')` binding is an import, not a
/// module-scope data binding: a node for it shadowed the class the required
/// file exports. [`find_require_call`] matches any `identifier(...)` callee,
/// so the name is checked here (a real `const x = factory()` keeps its node).
pub fn js_value_is_require(value: Node<'_>, source: &[u8]) -> bool {
    find_require_call(Some(value))
        .and_then(|call| call.child_by_field_name("function"))
        .is_some_and(|function| read_text(function, source) == "require")
}
/// `_js_require_resolves_locally` (Graphify 0.9.96, #4688): the string
/// argument of a `require(...)` binding resolves to a file in the corpus. A
/// require of an external package has no file to redirect `new X()` or
/// `extends X` to, so its binding node stays.
pub fn js_require_resolves_locally(value: Node<'_>, source: &[u8], path: &str) -> bool {
    let Some(args) =
        find_require_call(Some(value)).and_then(|c| c.child_by_field_name("arguments"))
    else {
        return false;
    };
    let raw = children(args)
        .into_iter()
        .filter(|a| a.kind_name() == "string")
        .map(|a| {
            read_text(a, source)
                .trim_matches(['\'', '"', '`', ' '])
                .to_string()
        })
        .find(|raw| !raw.is_empty());
    raw.and_then(|raw| super::resolution_js::resolve_js_import_target(&raw, path))
        .is_some_and(|(_, resolved)| resolved.is_some())
}
/// `_js_free_require_call` (Graphify 0.9.127, #5731): a `require(...)` call
/// that the declaration scan does not see: one that is not the value of a
/// `const`/`let`/`var` declarator (optionally under `.x` accessors), e.g. an
/// array element, a call argument, an object value, an assignment's right
/// side or a bare statement.
pub fn js_free_require_call(node: Node<'_>, source: &[u8]) -> bool {
    if node.kind_name() != "call_expression" {
        return false;
    }
    if !node
        .child_by_field_name("function")
        .is_some_and(|f| f.kind_name() == "identifier" && read_text(f, source) == "require")
    {
        return false;
    }
    let mut top = node;
    while let Some(p) = top.parent().filter(|p| {
        p.kind_name() == "member_expression" && p.child_by_field_name("object") == Some(top)
    }) {
        top = p;
    }
    let decl = top.parent();
    !decl.is_some_and(|d| {
        d.kind_name() == "variable_declarator"
            && d.child_by_field_name("value") == Some(top)
            && d.parent().is_some_and(|p| {
                matches!(
                    p.kind_name(),
                    "lexical_declaration" | "variable_declaration"
                )
            })
    })
}
pub fn find_require_call(node: Option<Node<'_>>) -> Option<Node<'_>> {
    let n = node?;
    if n.kind_name() == "call_expression"
        && n.child_by_field_name("function")
            .is_some_and(|f| f.kind_name() == "identifier")
    {
        return Some(n);
    }
    if n.kind_name() == "member_expression" {
        find_require_call(n.child_by_field_name("object"))
    } else {
        None
    }
}
pub fn js_topmost_closures<'a>(node: Node<'a>, out: &mut Vec<Node<'a>>) {
    for c in children(node) {
        if set("_JS_FUNCTION_VALUE_TYPES").contains(c.kind_name()) {
            out.push(c)
        } else {
            js_topmost_closures(c, out)
        }
    }
}
pub fn js_member_assignment_target(
    node: Option<Node<'_>>,
    source: &[u8],
) -> Option<(String, Option<String>, String)> {
    let n = node.filter(|n| n.kind_name() == "member_expression")?;
    let member = read_text(n.child_by_field_name("property")?, source);
    if member.is_empty() {
        return None;
    }
    let obj = n.child_by_field_name("object")?;
    match obj.kind_name() {
        "this" => Some(("this".into(), None, member)),
        "identifier" => {
            let name = read_text(obj, source);
            if name == "exports" {
                Some(("exports".into(), None, member))
            } else {
                Some(("object".into(), Some(name), member))
            }
        }
        "member_expression" => {
            let inner = obj.child_by_field_name("object")?;
            let prop = obj.child_by_field_name("property")?;
            if inner.kind_name() != "identifier" {
                return None;
            }
            let inner_name = read_text(inner, source);
            let prop_name = read_text(prop, source);
            if inner_name == "module" && prop_name == "exports" {
                Some(("exports".into(), None, member))
            } else if prop_name == "prototype" {
                Some(("prototype".into(), Some(inner_name), member))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// `_js_find_exported_objects` (0.9.77, #3778): identifiers a JS module
/// exports through ESM `export` forms or CommonJS `module.exports`/`exports`
/// assignments, so `Obj.method = fn` on an exported object becomes a method.
pub fn js_find_exported_objects(program: Node<'_>, source: &[u8]) -> BTreeSet<String> {
    let mut exported = BTreeSet::new();
    if program.kind_name() != "program" {
        return exported;
    }
    let is_exports = |text: &str| {
        matches!(text, "module.exports" | "exports")
            || text.starts_with("module.exports.")
            || text.starts_with("exports.")
    };
    fn declarators(n: Node<'_>) -> Vec<Node<'_>> {
        children(n)
            .into_iter()
            .filter(|d| d.kind_name() == "variable_declarator")
            .collect()
    }
    for child in children(program) {
        match child.kind_name() {
            "export_statement" => {
                for c in children(child) {
                    match c.kind_name() {
                        "identifier" => {
                            exported.insert(read_text(c, source));
                        }
                        "export_clause" => {
                            for spec in children(c)
                                .into_iter()
                                .filter(|s| s.kind_name() == "export_specifier")
                            {
                                if let Some(name) = spec.child_by_field_name("name") {
                                    exported.insert(read_text(name, source));
                                }
                            }
                        }
                        "variable_declaration" | "lexical_declaration" => {
                            for d in declarators(c) {
                                if let Some(name) = d
                                    .child_by_field_name("name")
                                    .filter(|n| n.kind_name() == "identifier")
                                {
                                    exported.insert(read_text(name, source));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            "variable_declaration" | "lexical_declaration" => {
                for d in declarators(child) {
                    let (Some(name), Some(value)) = (
                        d.child_by_field_name("name"),
                        d.child_by_field_name("value"),
                    ) else {
                        continue;
                    };
                    if name.kind_name() != "identifier" {
                        continue;
                    }
                    let name = read_text(name, source);
                    let mut current = Some(value);
                    while let Some(assign) =
                        current.filter(|c| c.kind_name() == "assignment_expression")
                    {
                        if assign
                            .child_by_field_name("left")
                            .is_some_and(|l| is_exports(&read_text(l, source)))
                        {
                            exported.insert(name.clone());
                            break;
                        }
                        current = assign.child_by_field_name("right");
                    }
                    if current.is_some_and(|c| {
                        matches!(read_text(c, source).as_str(), "module.exports" | "exports")
                    }) {
                        exported.insert(name);
                    }
                }
            }
            "expression_statement" => {
                let Some(assign) = first_child(child, &["assignment_expression"]) else {
                    continue;
                };
                if !assign
                    .child_by_field_name("left")
                    .is_some_and(|l| is_exports(&read_text(l, source)))
                {
                    continue;
                }
                let mut current = assign.child_by_field_name("right");
                while let Some(inner) = current.filter(|c| c.kind_name() == "assignment_expression")
                {
                    if let Some(left) = inner
                        .child_by_field_name("left")
                        .filter(|l| l.kind_name() == "identifier")
                    {
                        exported.insert(read_text(left, source));
                    }
                    current = inner.child_by_field_name("right");
                }
                match current {
                    Some(c) if c.kind_name() == "identifier" => {
                        exported.insert(read_text(c, source));
                    }
                    Some(c) if c.kind_name() == "object" => {
                        for prop in children(c) {
                            match prop.kind_name() {
                                "shorthand_property_identifier" => {
                                    exported.insert(read_text(prop, source));
                                }
                                "pair" => {
                                    if let Some(v) = prop
                                        .child_by_field_name("value")
                                        .filter(|v| v.kind_name() == "identifier")
                                    {
                                        exported.insert(read_text(v, source));
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    exported
}

/// Names bound in one Python scope, module-root plain-import counts, whether
/// the scope binds names in ways the guard cannot follow, and the names it
/// binds other than by an import (parameters, assignments, definitions).
type ShadowFacts = (
    BTreeSet<String>,
    BTreeMap<String, usize>,
    bool,
    BTreeSet<String>,
);

const PYTHON_DYNAMIC_NAMESPACE_NAMES: [&str; 7] = [
    "exec", "eval", "globals", "locals", "vars", "setattr", "delattr",
];

/// Conservative lexical guard for plain external Python module receivers
/// (Graphify 6868fff and 33edd89, `_python_receiver_shadow_checker`).
///
/// A module-root plain import is the only eligible binding. Any other binding
/// of the receiver in an enclosing scope fails closed regardless of statement
/// order, as do dynamic namespace operations and unparseable scopes. Scope
/// facts are cached because every member call in a scope asks again.
pub struct PythonReceiverShadow {
    dynamic_binding: bool,
    scopes: BTreeMap<usize, ShadowFacts>,
    /// A module-instance query (Graphify 0.9.102): the exact module-level
    /// declaration and assignment nodes it proved, by name; every other
    /// binding still shadows.
    module_bindings: Option<BTreeMap<String, BTreeSet<usize>>>,
}

impl PythonReceiverShadow {
    pub fn new(root: Node<'_>, source: &[u8]) -> Self {
        // A nested function can rebind module or captured names later, and
        // namespace operations can replace an import without an assignment.
        let mut dynamic_binding = false;
        let mut pending = vec![root];
        while let Some(node) = pending.pop() {
            // Namespace mutators can be called directly, qualified, or saved
            // under an alias, so references fail closed as well as calls.
            let kind = node.kind_name();
            if matches!(kind, "global_statement" | "nonlocal_statement")
                || (kind == "identifier"
                    && PYTHON_DYNAMIC_NAMESPACE_NAMES.contains(&read_text(node, source).as_str()))
            {
                dynamic_binding = true;
                break;
            }
            pending.extend(named(node));
        }
        Self {
            dynamic_binding,
            scopes: BTreeMap::new(),
            module_bindings: None,
        }
    }

    /// [`Self::new`] for a proved module instance: the bindings it allows.
    pub fn with_module_bindings(
        root: Node<'_>,
        source: &[u8],
        bindings: BTreeMap<String, BTreeSet<usize>>,
    ) -> Self {
        let mut shadow = Self::new(root, source);
        shadow.module_bindings = Some(bindings);
        shadow
    }
    pub fn is_shadowed(&mut self, call: Node<'_>, receiver: &str, source: &[u8]) -> bool {
        self.is_shadowed_with(call, receiver, source, false)
    }
    /// [`Self::is_shadowed`]; `package_root`: the receiver is the root of a
    /// dotted module path (`pkg` in `pkg.sub.f()`), which `import pkg.a` and
    /// `import pkg.b` both bind to one package, so repeated plain imports are
    /// fine (Graphify 0.9.132, #6168).
    pub fn is_shadowed_with(
        &mut self,
        call: Node<'_>,
        receiver: &str,
        source: &[u8],
        package_root: bool,
    ) -> bool {
        let mut found_module = false;
        let mut node = Some(call);
        while let Some(current) = node {
            let kind = current.kind_name();
            if matches!(
                kind,
                "module" | "function_definition" | "class_definition" | "lambda"
            ) {
                let dynamic_binding = self.dynamic_binding;
                let allowed = self.module_bindings.as_ref();
                let (bound, plain_imports, unsafe_scope, _) =
                    self.scopes.entry(current.id()).or_insert_with(|| {
                        python_shadow_facts(current, source, dynamic_binding, allowed)
                    });
                if *unsafe_scope || bound.contains(receiver) {
                    return true;
                }
                if kind == "module" {
                    found_module = true;
                    match allowed {
                        Some(allowed) => {
                            if !allowed.contains_key(receiver)
                                || plain_imports.get(receiver).is_some_and(|&n| n > 0)
                            {
                                return true;
                            }
                        }
                        None if package_root => {
                            if plain_imports.get(receiver).is_none_or(|&n| n == 0) {
                                return true;
                            }
                        }
                        None => {
                            if plain_imports.get(receiver) != Some(&1) {
                                return true;
                            }
                        }
                    }
                }
            }
            node = current.parent();
        }
        !found_module
    }
    /// Whether a function or lambda around `call` binds `receiver` itself, as
    /// a parameter or by anything but an import. [`Self::is_shadowed`] is
    /// also true wherever the binding cannot be proved: a star import, a
    /// `global` statement, a function-local import, a syntax error.
    pub fn is_rebound_locally(&mut self, call: Node<'_>, receiver: &str, source: &[u8]) -> bool {
        let mut node = Some(call);
        while let Some(current) = node {
            if matches!(current.kind_name(), "function_definition" | "lambda") {
                let dynamic_binding = self.dynamic_binding;
                let allowed = self.module_bindings.as_ref();
                let facts = self.scopes.entry(current.id()).or_insert_with(|| {
                    python_shadow_facts(current, source, dynamic_binding, allowed)
                });
                if facts.3.contains(receiver) {
                    return true;
                }
                // Its own import of the name hides an outer function's.
                if facts.0.contains(receiver) {
                    return false;
                }
            }
            node = current.parent();
        }
        false
    }
}

fn python_shadow_facts(
    scope: Node<'_>,
    source: &[u8],
    dynamic_binding: bool,
    allowed: Option<&BTreeMap<String, BTreeSet<usize>>>,
) -> ShadowFacts {
    let module = scope.kind_name() == "module";
    let mut scan = ShadowScan {
        source,
        scope,
        allowed,
        bound: BTreeSet::new(),
        rebound: BTreeSet::new(),
        plain_imports: BTreeMap::new(),
        unsafe_scope: scope.has_error()
            || scope.child_by_field_name("type_parameters").is_some()
            || (module && dynamic_binding),
    };
    if matches!(scope.kind_name(), "function_definition" | "lambda") {
        let params = python_param_names(scope.child_by_field_name("parameters"), source);
        scan.rebound.extend(params.iter().cloned());
        scan.bound.extend(params);
    }
    let body = if module {
        Some(scope)
    } else {
        scope.child_by_field_name("body")
    };
    match body {
        Some(body) => scan.walk(body),
        None => scan.unsafe_scope = true,
    }
    (
        scan.bound,
        scan.plain_imports,
        scan.unsafe_scope,
        scan.rebound,
    )
}

struct ShadowScan<'a, 't> {
    source: &'a [u8],
    scope: Node<'t>,
    allowed: Option<&'a BTreeMap<String, BTreeSet<usize>>>,
    bound: BTreeSet<String>,
    rebound: BTreeSet<String>,
    plain_imports: BTreeMap<String, usize>,
    unsafe_scope: bool,
}

impl ShadowScan<'_, '_> {
    /// Bind `names` at `node`, except a module-level binding a module-instance
    /// query proved (Graphify 0.9.102).
    fn bind_names(&mut self, node: Node<'_>, names: impl IntoIterator<Item = String>) {
        for name in names {
            let proved = self.scope.kind_name() == "module"
                && self
                    .allowed
                    .is_some_and(|a| a.get(&name).is_some_and(|ids| ids.contains(&node.id())));
            if !proved {
                self.bound.insert(name);
            }
        }
    }
    fn walk(&mut self, node: Node<'_>) {
        for child in named(node) {
            let kind = child.kind_name();
            match kind {
                "function_definition" | "class_definition" => {
                    match child.child_by_field_name("name") {
                        Some(name) => {
                            let name = read_text(name, self.source);
                            self.rebound.insert(name.clone());
                            self.bind_names(child, [name]);
                        }
                        None => self.unsafe_scope = true,
                    }
                    continue;
                }
                "lambda" => continue,
                "global_statement" | "nonlocal_statement" | "match_statement" | "ERROR" => {
                    self.unsafe_scope = true;
                    continue;
                }
                "import_statement" | "import_from_statement" => {
                    match python_import_names(child, self.source) {
                        None => self.unsafe_scope = true,
                        Some(names)
                            if kind == "import_statement"
                                && self.scope.kind_name() == "module"
                                && node == self.scope =>
                        {
                            for name in names {
                                *self.plain_imports.entry(name).or_default() += 1;
                            }
                        }
                        Some(names) => self.bind_names(child, names),
                    }
                    continue;
                }
                "assignment" | "augmented_assignment" | "for_statement" | "for_in_clause" => {
                    let mut assigned = BTreeSet::new();
                    if !python_target_names(
                        child.child_by_field_name("left"),
                        self.source,
                        &mut assigned,
                    ) {
                        self.unsafe_scope = true;
                    }
                    // `pkg.debug = True` binds no name.
                    self.rebound
                        .extend(super::resolution_facts::python_target_names(
                            child.child_by_field_name("left"),
                            self.source,
                        ));
                    self.bind_names(child, assigned);
                }
                "type_alias_statement" => {
                    let name = child
                        .child_by_field_name("left")
                        .map(|left| {
                            let text = read_text(left, self.source);
                            let head = text.split('[').next().unwrap_or_default();
                            head.trim_matches(crate::dedup_strings::whitespace)
                                .to_string()
                        })
                        .unwrap_or_default();
                    if crate::extract_python::is_identifier(&name) {
                        self.rebound.insert(name.clone());
                        self.bound.insert(name);
                    } else {
                        self.unsafe_scope = true;
                    }
                }
                "named_expression" => self.require_targets(child.child_by_field_name("name")),
                "with_item" => {
                    let alias = child.child_by_field_name("alias").or_else(|| {
                        child
                            .child_by_field_name("value")
                            .filter(|value| value.kind_name() == "as_pattern")
                            .and_then(|value| value.child_by_field_name("alias"))
                    });
                    if alias.is_some() {
                        self.require_targets(alias)
                    }
                }
                "as_pattern" if node.kind_name() == "except_clause" => {
                    self.require_targets(child.child_by_field_name("alias"))
                }
                "delete_statement" => {
                    for item in named(child) {
                        self.require_targets(Some(item))
                    }
                }
                _ => {}
            }
            self.walk(child);
        }
    }

    fn require_targets(&mut self, target: Option<Node<'_>>) {
        if !python_target_names(target, self.source, &mut self.bound) {
            self.unsafe_scope = true;
        }
        self.rebound
            .extend(super::resolution_facts::python_target_names(
                target,
                self.source,
            ));
    }
}

/// `_python_module_instance_types` (Graphify 0.9.102): module-level
/// `name = Ctor(...)` bindings whose constructor is a class declared or
/// imported once before the assignment, with neither name rebound anywhere
/// else; `receiver -> (class name, its shadow checker)`.
pub fn python_module_instance_types(
    root: Node<'_>,
    source: &[u8],
) -> BTreeMap<String, (String, PythonReceiverShadow)> {
    let mut declarations: BTreeMap<String, Vec<(String, Node<'_>)>> = BTreeMap::new();
    let mut assignments = vec![];
    for statement in named(root) {
        match statement.kind_name() {
            "class_definition" => {
                if let Some(name) = statement.child_by_field_name("name") {
                    let name = read_text(name, source);
                    declarations
                        .entry(name.clone())
                        .or_default()
                        .push((name, statement));
                }
            }
            "import_from_statement" => {
                let mut cursor = statement.walk();
                for item in statement.children_by_field_name("name", &mut cursor) {
                    let (name, local) = if item.kind_name() == "aliased_import" {
                        (
                            item.child_by_field_name("name")
                                .map(|n| read_text(n, source)),
                            item.child_by_field_name("alias")
                                .map(|n| read_text(n, source)),
                        )
                    } else {
                        let text = read_text(item, source);
                        (Some(text.clone()), Some(text))
                    };
                    if let (Some(name), Some(local)) = (name, local)
                        && crate::extract_python::is_identifier(&name)
                        && crate::extract_python::is_identifier(&local)
                    {
                        declarations
                            .entry(local)
                            .or_default()
                            .push((name, statement));
                    }
                }
            }
            "expression_statement" => assignments.extend(
                named(statement)
                    .into_iter()
                    .filter(|c| c.kind_name() == "assignment"),
            ),
            _ => {}
        }
    }
    let mut instances = BTreeMap::new();
    for assignment in assignments {
        let (Some(left), Some(right)) = (
            assignment.child_by_field_name("left"),
            assignment.child_by_field_name("right"),
        ) else {
            continue;
        };
        if left.kind_name() != "identifier" || right.kind_name() != "call" {
            continue;
        }
        let Some(function) = right
            .child_by_field_name("function")
            .filter(|f| f.kind_name() == "identifier")
        else {
            continue;
        };
        let (receiver, constructor) = (read_text(left, source), read_text(function, source));
        let Some([(class, declaration)]) = declarations.get(&constructor).map(Vec::as_slice) else {
            continue;
        };
        if declaration.start_byte() >= assignment.start_byte() {
            continue;
        }
        let mut allowed: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
        allowed
            .entry(constructor.clone())
            .or_default()
            .insert(declaration.id());
        allowed
            .entry(receiver.clone())
            .or_default()
            .insert(assignment.id());
        let mut shadow = PythonReceiverShadow::with_module_bindings(root, source, allowed);
        if !shadow.is_shadowed(assignment, &constructor, source)
            && !shadow.is_shadowed(assignment, &receiver, source)
        {
            instances.insert(receiver, (class.clone(), shadow));
        }
    }
    instances
}
fn python_target_names(
    node: Option<Node<'_>>,
    source: &[u8],
    names: &mut BTreeSet<String>,
) -> bool {
    let Some(node) = node else { return false };
    match node.kind_name() {
        "identifier" => {
            names.insert(read_text(node, source));
            true
        }
        "tuple_pattern"
        | "list_pattern"
        | "pattern_list"
        | "parenthesized_expression"
        | "as_pattern_target" => named(node)
            .into_iter()
            .all(|child| python_target_names(Some(child), source, names)),
        "attribute" | "subscript" => python_target_names(
            node.child_by_field_name("object")
                .or_else(|| named(node).into_iter().next()),
            source,
            names,
        ),
        _ => false,
    }
}

fn python_import_names(node: Node<'_>, source: &[u8]) -> Option<Vec<String>> {
    let mut names = Vec::new();
    let mut past_import = false;
    for item in children(node) {
        match item.kind_name() {
            "import" => past_import = true,
            _ if !past_import => {}
            "aliased_import" => names.push(read_text(item.child_by_field_name("alias")?, source)),
            "dotted_name" => names.push(
                read_text(item, source)
                    .split('.')
                    .next()
                    .unwrap_or_default()
                    .to_string(),
            ),
            "wildcard_import" => return None,
            _ => {}
        }
    }
    Some(names)
}

/// `_python_param_shadow_checker` (Graphify 0.9.119, #5418): whether a name
/// at a call reads a parameter of an enclosing function, own or captured.
/// A function's parameters are visible only from its body; a nested
/// `def`/`class`, an import or `global` in a nearer scope rebinds the name
/// and stops the walk; a class body is visible only to code directly in it.
#[derive(Default)]
pub struct PythonParamShadow {
    scopes: BTreeMap<usize, (BTreeSet<String>, BTreeSet<String>)>,
}
impl PythonParamShadow {
    fn rebound_names(body: Node<'_>, source: &[u8]) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        let mut pending = named(body);
        while let Some(node) = pending.pop() {
            match node.kind_name() {
                "function_definition" | "class_definition" => {
                    if let Some(name) = node.child_by_field_name("name") {
                        names.insert(read_text(name, source));
                    }
                }
                "global_statement" => {
                    names.extend(named(node).into_iter().map(|c| read_text(c, source)));
                }
                kind @ ("import_statement" | "import_from_statement") => {
                    let mut cursor = node.walk();
                    for item in node.children_by_field_name("name", &mut cursor) {
                        let alias = item.child_by_field_name("alias");
                        let text = read_text(alias.unwrap_or(item), source);
                        names.insert(if kind == "import_statement" {
                            text.split('.').next().unwrap_or("").to_string()
                        } else {
                            text
                        });
                    }
                }
                "lambda" => {}
                _ => pending.extend(named(node)),
            }
        }
        names
    }
    pub fn is_shadowed(&mut self, call: Node<'_>, name: &str, source: &[u8]) -> bool {
        let mut node = call;
        let mut nearest = true;
        while let Some(parent) = node.parent() {
            if matches!(
                parent.kind_name(),
                "function_definition" | "class_definition"
            ) && parent.child_by_field_name("body") == Some(node)
            {
                let is_function = parent.kind_name() == "function_definition";
                if is_function || nearest {
                    let (params, rebound) = self.scopes.entry(parent.id()).or_insert_with(|| {
                        (
                            super::engine_types::python_param_names(
                                parent.child_by_field_name("parameters"),
                                source,
                            ),
                            Self::rebound_names(node, source),
                        )
                    });
                    if rebound.contains(name) {
                        return false;
                    }
                    if is_function && params.contains(name) {
                        return true;
                    }
                }
                nearest = false;
            }
            node = parent;
        }
        false
    }
}
/// `_python_lambda_param_shadows` (Graphify 0.9.119): whether `name` at
/// `node` reads a parameter of an enclosing lambda (its body only: defaults
/// cannot see the lambda's own parameters), compared by NFKC with private
/// name mangling.
#[derive(Default)]
pub struct PythonLambdaShadow {
    bindings: BTreeMap<usize, (String, BTreeSet<String>)>,
}
impl PythonLambdaShadow {
    fn private_prefix(mut node: Node<'_>, source: &[u8]) -> String {
        use unicode_normalization::UnicodeNormalization;
        while let Some(parent) = node.parent() {
            if parent.kind_name() == "class_definition"
                && parent.child_by_field_name("body") == Some(node)
            {
                let Some(class_name) = parent.child_by_field_name("name") else {
                    return String::new();
                };
                let name = read_text(class_name, source).nfkc().collect::<String>();
                let name = name.trim_start_matches('_');
                return if name.is_empty() {
                    String::new()
                } else {
                    format!("_{name}")
                };
            }
            node = parent;
        }
        String::new()
    }
    fn binding_name(name: &str, prefix: &str) -> String {
        use unicode_normalization::UnicodeNormalization;
        let name = name.nfkc().collect::<String>();
        if name.starts_with("__") && !name.ends_with("__") {
            format!("{prefix}{name}")
        } else {
            name
        }
    }
    pub fn shadows(&mut self, mut node: Node<'_>, name: &str, source: &[u8]) -> bool {
        while let Some(parent) = node.parent() {
            if matches!(
                parent.kind_name(),
                "function_definition" | "class_definition" | "module"
            ) {
                break;
            }
            if parent.kind_name() == "lambda" && parent.child_by_field_name("body") == Some(node) {
                let (prefix, params) = self.bindings.entry(parent.id()).or_insert_with(|| {
                    let prefix = Self::private_prefix(parent, source);
                    let params = super::engine_types::python_param_names(
                        parent.child_by_field_name("parameters"),
                        source,
                    )
                    .iter()
                    .map(|p| Self::binding_name(p, &prefix))
                    .collect();
                    (prefix, params)
                });
                if params.contains(&Self::binding_name(name, prefix)) {
                    return true;
                }
            }
            node = parent;
        }
        false
    }
}
/// `_ts_alias_object_type` (Graphify 0.9.121): the object literal of a
/// direct alias (`type A = { ... }`) or an unqualified `Readonly<{ ... }>`
/// alias.
pub fn ts_alias_object_type<'t>(node: Node<'t>, source: &[u8]) -> Option<Node<'t>> {
    ts_object_literal_type(node.child_by_field_name("value")?, source)
}
/// `_ts_object_literal_type` (Graphify 0.9.122): a direct object literal
/// type, or one wrapped in an unqualified `Readonly<...>`.
pub fn ts_object_literal_type<'t>(value: Node<'t>, source: &[u8]) -> Option<Node<'t>> {
    if value.kind_name() != "generic_type" {
        return (value.kind_name() == "object_type").then_some(value);
    }
    let name = value
        .child_by_field_name("name")
        .filter(|n| n.kind_name() == "type_identifier" && read_text(*n, source) == "Readonly")?;
    let _ = name;
    let arguments = value.child_by_field_name("type_arguments")?;
    let types = named(arguments)
        .into_iter()
        .filter(|c| !c.is_extra())
        .collect::<Vec<_>>();
    match types.as_slice() {
        [only] if only.kind_name() == "object_type" => Some(*only),
        _ => None,
    }
}
const TS_LEXICAL_SCOPES: [&str; 3] = ["program", "statement_block", "switch_body"];
fn ts_enclosing_scope(node: Node<'_>) -> Option<Node<'_>> {
    let mut scope = node.parent();
    while let Some(s) = scope.filter(|s| !TS_LEXICAL_SCOPES.contains(&s.kind_name())) {
        scope = s.parent();
    }
    scope
}
fn ts_namespace_exports(node: Node<'_>, body: Node<'_>, declaration_file: bool) -> bool {
    let mut parent = node.parent();
    if let Some(p) = parent.filter(|p| p.kind_name() == "ambient_declaration") {
        parent = p.parent();
    }
    if parent.is_some_and(|p| p.kind_name() == "export_statement") {
        return true;
    }
    if node.kind_name().starts_with("import_") {
        return false;
    }
    // Ambient namespaces export their members implicitly unless the body
    // holds an export declaration such as `export {}` or `export = name`.
    let mut context = Some(body);
    while !declaration_file && let Some(c) = context {
        if c.kind_name() == "ambient_declaration" {
            break;
        }
        context = c.parent();
    }
    if context.is_none() {
        return false;
    }
    !named(body).into_iter().any(|c| {
        c.kind_name() == "export_statement" && c.child_by_field_name("declaration").is_none()
    })
}
/// `_ts_namespace_scope`: a namespace body that shares exported members
/// within this file, as `(owning lexical scope, namespace path)`.
fn ts_namespace_scope<'t>(
    body: Node<'t>,
    source: &[u8],
    declaration_file: bool,
) -> Option<(Node<'t>, Vec<String>)> {
    let namespace = body
        .parent()
        .filter(|n| matches!(n.kind_name(), "internal_module" | "module"))?;
    let name = namespace.child_by_field_name("name").or_else(|| {
        named(namespace)
            .into_iter()
            .find(|c| matches!(c.kind_name(), "identifier" | "nested_identifier" | "string"))
    })?;
    let scope = ts_enclosing_scope(namespace)?;
    let parts = if name.kind_name() == "string" {
        let text = read_text(name, source);
        let inner = text.get(1..text.len().saturating_sub(1)).unwrap_or("");
        vec![format!("\"{inner}\"")]
    } else {
        let mut parts = vec![];
        let mut stack = vec![name];
        while let Some(n) = stack.pop() {
            if matches!(n.kind_name(), "identifier" | "property_identifier") {
                parts.push(read_text(n, source));
            }
            let mut kids = children(n);
            kids.reverse();
            stack.extend(kids);
        }
        parts
    };
    if ts_namespace_exports(namespace, scope, declaration_file)
        && let Some((owner, mut outer)) = ts_namespace_scope(scope, source, declaration_file)
    {
        outer.extend(parts);
        return Some((owner, outer));
    }
    Some((scope, parts))
}
/// Local type bindings named `Readonly` (their lexical scopes) and the
/// namespace exports of that name (`_ts_readonly_binding_scopes`).
pub type TsReadonlyBindings = (BTreeSet<usize>, BTreeSet<(usize, Vec<String>)>);
pub fn ts_readonly_binding_scopes(
    root: Node<'_>,
    source: &[u8],
    class_types: &BTreeSet<String>,
    declaration_file: bool,
) -> TsReadonlyBindings {
    ts_type_binding_scopes(root, source, class_types, declaration_file, "Readonly")
}
/// `_ts_type_binding_scopes` (Graphify 0.9.123, 809666e5): lexical and
/// exported namespace bindings of a utility type name.
pub fn ts_type_binding_scopes(
    root: Node<'_>,
    source: &[u8],
    class_types: &BTreeSet<String>,
    declaration_file: bool,
    type_name: &str,
) -> TsReadonlyBindings {
    let mut scopes = BTreeSet::new();
    let mut exports = BTreeSet::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let mut kids = children(node);
        kids.reverse();
        stack.extend(kids);
        let kind = node.kind_name();
        let name = if class_types.contains(kind) || kind == "type_parameter" {
            node.child_by_field_name("name")
        } else if kind == "import_specifier" {
            node.child_by_field_name("alias")
                .or_else(|| node.child_by_field_name("name"))
        } else if matches!(
            kind,
            "import_clause" | "namespace_import" | "import_require_clause" | "import_alias"
        ) {
            named(node)
                .into_iter()
                .find(|c| c.kind_name() == "identifier")
        } else {
            continue;
        };
        let Some(parent) = node.parent() else {
            continue;
        };
        if name.is_none_or(|n| read_text(n, source) != type_name) {
            continue;
        }
        let scope = if kind == "type_parameter" {
            parent.parent()
        } else {
            ts_enclosing_scope(node)
        };
        let Some(scope) = scope else { continue };
        scopes.insert(scope.id());
        if kind != "type_parameter"
            && ts_namespace_exports(node, scope, declaration_file)
            && let Some((owner, parts)) = ts_namespace_scope(scope, source, declaration_file)
        {
            exports.insert((owner.id(), parts));
        }
    }
    (scopes, exports)
}
/// `_ts_has_readonly_binding`: whether `Readonly` names a local binding at
/// `alias` rather than the global utility type.
pub fn ts_has_readonly_binding(
    alias: Node<'_>,
    source: &[u8],
    declaration_file: bool,
    bindings: &TsReadonlyBindings,
) -> bool {
    let (scopes, exports) = bindings;
    let mut scope = Some(alias);
    while let Some(s) = scope {
        if scopes.contains(&s.id()) {
            return true;
        }
        if !exports.is_empty()
            && s.kind_name() == "statement_block"
            && let Some((owner, parts)) = ts_namespace_scope(s, source, declaration_file)
            && (1..=parts.len()).any(|n| exports.contains(&(owner.id(), parts[..n].to_vec())))
        {
            return true;
        }
        scope = s.parent();
    }
    false
}

/// `_ts_receiver_type_binding` (Graphify 0.9.122, a6f205d2, #5529): the
/// closest same-file declaration (a type parameter list, a class-like
/// declaration) or unaliased named import of type `name`; the scope itself
/// when several bind it there.
pub fn ts_receiver_type_binding<'t>(
    node: Node<'t>,
    name: &str,
    source: &[u8],
    class_types: &dyn Fn(&str) -> bool,
) -> Option<Node<'t>> {
    let (scope, declarations) = ts_receiver_type_declarations(node, name, source, class_types);
    match declarations.as_slice() {
        [one] => Some(*one),
        _ => scope,
    }
}

/// `_ts_receiver_type_declarations` (Graphify 0.9.124, 0da66db2, #5612):
/// the closest lexical scope binding type `name` and the declarations
/// binding it there (a type parameter list stands for its owner's).
pub fn ts_receiver_type_declarations<'t>(
    node: Node<'t>,
    name: &str,
    source: &[u8],
    class_types: &dyn Fn(&str) -> bool,
) -> (Option<Node<'t>>, Vec<Node<'t>>) {
    let mut scope = node.parent();
    while let Some(s) = scope {
        if let Some(params) = s.child_by_field_name("type_parameters")
            && named(params).into_iter().any(|c| {
                c.kind_name() == "type_parameter"
                    && c.child_by_field_name("name")
                        .is_some_and(|i| read_text(i, source) == name)
            })
        {
            return (Some(s), vec![params]);
        }
        if TS_LEXICAL_SCOPES.contains(&s.kind_name()) {
            let mut declarations = vec![];
            for child in named(s) {
                let mut child = Some(child);
                if let Some(c) = child.filter(|c| c.kind_name() == "export_statement") {
                    child = c.child_by_field_name("declaration");
                }
                if let Some(c) = child.filter(|c| c.kind_name() == "ambient_declaration") {
                    child = named(c).into_iter().next();
                }
                let Some(child) = child else { continue };
                if class_types(child.kind_name())
                    && child
                        .child_by_field_name("name")
                        .is_some_and(|i| read_text(i, source) == name)
                {
                    declarations.push(child);
                }
                if child.kind_name() == "import_statement" {
                    let mut stack = vec![child];
                    let mut found = vec![];
                    while let Some(n) = stack.pop() {
                        if n.kind_name() == "import_specifier"
                            && n.child_by_field_name("alias").is_none()
                            && n.child_by_field_name("name")
                                .is_some_and(|i| read_text(i, source) == name)
                        {
                            found.push(n);
                        }
                        let mut kids = children(n);
                        kids.reverse();
                        stack.extend(kids);
                    }
                    declarations.extend(found);
                }
            }
            if !declarations.is_empty() {
                return (Some(s), declarations);
            }
        }
        scope = s.parent();
    }
    (None, vec![])
}

/// `_ts_merged_interface_bodies` (Graphify 0.9.124, #5612): the bodies of
/// same-file, module-scope merges of non-generic interfaces; empty for
/// anything else.
pub fn ts_merged_interface_bodies<'t>(
    scope: Option<Node<'t>>,
    declarations: &[Node<'t>],
) -> Vec<Node<'t>> {
    if scope.is_none_or(|s| s.kind_name() != "program") || declarations.len() < 2 {
        return vec![];
    }
    let mut bodies = vec![];
    for declaration in declarations {
        let body = declaration.child_by_field_name("body");
        let Some(body) = body.filter(|b| {
            declaration.kind_name() == "interface_declaration"
                && !declaration.has_error()
                && declaration.child_by_field_name("type_parameters").is_none()
                && b.kind_name() == "interface_body"
        }) else {
            return vec![];
        };
        bodies.push(body);
    }
    bodies
}

/// `_ts_property_receiver_type` (Graphify 0.9.122, a6f205d2, #5529): read
/// `const alias = parameter.property` in `block`, where the parameter is
/// annotated with an object type (inline or a same-file non-generic alias)
/// whose one member `property` is a non-optional property typed by a plain
/// type name declared at the top of this file or imported by name. Returns
/// `(end byte of the alias declarator, type name, imported)`.
pub fn ts_property_receiver_type(
    block: Node<'_>,
    name: &str,
    source: &[u8],
    bindings: &mut JsReceiverBindings,
    // Whether an object literal found is usable (not under a shadowed
    // `Readonly`).
    object_literal_type: &dyn Fn(Node<'_>) -> bool,
    class_types: &dyn Fn(&str) -> bool,
) -> Option<(usize, String, bool)> {
    let mut alias = None;
    for declaration in named(block) {
        if declaration.kind_name() != "lexical_declaration"
            || !children(declaration)
                .iter()
                .any(|c| c.kind_name() == "const")
        {
            continue;
        }
        alias = named(declaration).into_iter().find(|c| {
            c.kind_name() == "variable_declarator"
                && c.child_by_field_name("name")
                    .is_some_and(|t| t.kind_name() == "identifier" && read_text(t, source) == name)
        });
        if alias.is_some() {
            break;
        }
    }
    let alias = alias?;
    let value = alias.child_by_field_name("value")?;
    if alias.child_by_field_name("type").is_some()
        || value.kind_name() != "member_expression"
        || value.child_by_field_name("optional_chain").is_some()
    {
        return None;
    }
    let base = value
        .child_by_field_name("object")
        .filter(|b| b.kind_name() == "identifier")?;
    let prop = value
        .child_by_field_name("property")
        .filter(|p| p.kind_name() == "property_identifier")?;
    let mut shape = ts_parameter_annotation(base, source, bindings);
    if let Some(sh) = shape.filter(|s| s.kind_name() == "type_identifier") {
        let binding = ts_receiver_type_binding(sh, &read_text(sh, source), source, class_types)
            .filter(|b| {
                b.kind_name() == "type_alias_declaration"
                    && b.child_by_field_name("type_parameters").is_none()
            })?;
        shape = binding.child_by_field_name("value");
    }
    let body = ts_object_literal_type(shape?, source).filter(|b| object_literal_type(*b))?;
    let prop_name = read_text(prop, source);
    let members = named(body)
        .into_iter()
        .filter(|item| {
            item.child_by_field_name("name")
                .is_some_and(|m| read_text(m, source) == prop_name)
        })
        .collect::<Vec<_>>();
    let [member] = members.as_slice() else {
        return None;
    };
    if member.kind_name() != "property_signature" {
        return None;
    }
    let annotation = member.child_by_field_name("type")?;
    if children(*member).iter().any(|c| c.kind_name() == "?") {
        return None;
    }
    let declared = named(annotation)
        .into_iter()
        .filter(|c| !c.is_extra())
        .collect::<Vec<_>>();
    let [declared] = declared.as_slice() else {
        return None;
    };
    let (type_name, imported) = ts_named_receiver_type(*declared, source, class_types)?;
    Some((alias.end_byte(), type_name, imported))
}

/// `_ts_parameter_annotation` (Graphify 0.9.123, 809666e5): the annotation
/// of the nearest explicitly typed, named parameter `ident` binds.
pub fn ts_parameter_annotation<'t>(
    ident: Node<'t>,
    source: &[u8],
    bindings: &mut JsReceiverBindings,
) -> Option<Node<'t>> {
    let name = read_text(ident, source);
    let scope = bindings
        .binding_scope(ident, &name, source)
        .filter(|f| TS_FUNCTION_NODES.contains(&f.kind_name()))?;
    let params = scope.child_by_field_name("parameters")?;
    for param in named(params) {
        let Some(pattern) = param.child_by_field_name("pattern") else {
            continue;
        };
        if param.kind_name() == "required_parameter"
            && pattern.kind_name() == "identifier"
            && read_text(pattern, source) == name
            && let Some(annotation) = param.child_by_field_name("type")
        {
            return named(annotation).into_iter().find(|c| !c.is_extra());
        }
    }
    None
}

/// `_ts_named_receiver_type` (Graphify 0.9.123, 809666e5): a plain type
/// name declared at the top of this file `(name, false)` or imported by
/// name `(name, true)`.
pub fn ts_named_receiver_type(
    node: Node<'_>,
    source: &[u8],
    class_types: &dyn Fn(&str) -> bool,
) -> Option<(String, bool)> {
    ts_named_receiver_type_with(node, source, class_types, false)
}

/// [`ts_named_receiver_type`]; with `allow_merged_interfaces`, a name
/// several module-scope non-generic interfaces of this file merge into is
/// `(name, false)` too (Graphify 0.9.124, 0da66db2, #5612).
pub fn ts_named_receiver_type_with(
    node: Node<'_>,
    source: &[u8],
    class_types: &dyn Fn(&str) -> bool,
    allow_merged_interfaces: bool,
) -> Option<(String, bool)> {
    if node.kind_name() != "type_identifier" {
        return None;
    }
    let name = read_text(node, source);
    let (scope, declarations) = ts_receiver_type_declarations(node, &name, source, class_types);
    let [binding] = declarations.as_slice() else {
        if allow_merged_interfaces && !ts_merged_interface_bodies(scope, &declarations).is_empty() {
            return Some((name, false));
        }
        return None;
    };
    if binding.kind_name() == "import_specifier" {
        return Some((name, true));
    }
    if class_types(binding.kind_name()) && scope.is_some_and(|s| s.kind_name() == "program") {
        return Some((name, false));
    }
    None
}

/// `_ts_destructured_name` (Graphify 0.9.124, #5612): the local name and
/// property key of a simple object binding (`{ a }`, `{ key: a }`).
pub fn ts_destructured_name(pattern: Node<'_>, source: &[u8]) -> Option<(String, String)> {
    match pattern.kind_name() {
        "shorthand_property_identifier_pattern" => {
            let name = read_text(pattern, source);
            Some((name.clone(), name))
        }
        "pair_pattern" => {
            let key = pattern
                .child_by_field_name("key")
                .filter(|k| k.kind_name() == "property_identifier")?;
            let value = pattern
                .child_by_field_name("value")
                .filter(|v| v.kind_name() == "identifier")?;
            Some((read_text(value, source), read_text(key, source)))
        }
        _ => None,
    }
}

/// `_ts_write_operand`: a write target without parentheses and erased type
/// syntax (a type name is not written).
fn ts_write_operand(mut target: Node<'_>) -> Node<'_> {
    while matches!(
        target.kind_name(),
        "parenthesized_expression"
            | "as_expression"
            | "type_assertion"
            | "non_null_expression"
            | "satisfies_expression"
    ) {
        let kids = named(target)
            .into_iter()
            .filter(|c| !c.is_extra())
            .collect::<Vec<_>>();
        let next = if target.kind_name() == "type_assertion" {
            kids.last()
        } else {
            kids.first()
        };
        let Some(next) = next else {
            break;
        };
        target = *next;
    }
    target
}

/// `_ts_written_identifiers`: the identifiers on the left of a write,
/// destructuring writes and a member write's base included.
fn ts_written_identifiers<'t>(target: Node<'t>, out: &mut Vec<Node<'t>>) {
    let target = ts_write_operand(target);
    match target.kind_name() {
        "identifier" | "shorthand_property_identifier_pattern" => out.push(target),
        "pair_pattern" => {
            if let Some(value) = target.child_by_field_name("value") {
                ts_written_identifiers(value, out);
            }
        }
        "assignment_pattern" | "object_assignment_pattern" => {
            if let Some(left) = target.child_by_field_name("left") {
                ts_written_identifiers(left, out);
            }
        }
        "object_pattern" | "array_pattern" | "rest_pattern" => {
            for child in named(target) {
                ts_written_identifiers(child, out);
            }
        }
        "member_expression" | "subscript_expression" => {
            if let Some(base) = target.child_by_field_name("object") {
                let base = ts_write_operand(base);
                if base.kind_name() == "identifier" {
                    out.push(base);
                }
            }
        }
        _ => {}
    }
}

/// Potential writes per watched name (see [`ts_destructuring_facts`]).
pub type TsAliasWrites<'t> = BTreeMap<String, Vec<Node<'t>>>;
/// `_ts_destructuring_facts` (Graphify 0.9.124, #5612): the names object
/// destructuring binds anywhere in the file (they need a lexical lookup),
/// and per watched name the potential writes to it: the written
/// identifier, or the `for ... in/of` statement for a bare or `var` loop
/// target (it can assign an enclosing binding).
pub fn ts_destructuring_facts<'t>(
    root: Node<'t>,
    source: &[u8],
) -> (BTreeSet<String>, TsAliasWrites<'t>) {
    let mut names = BTreeSet::new();
    let mut receivers = BTreeSet::new();
    let mut potential_writes: Vec<(Node<'t>, Option<Node<'t>>)> = vec![];
    for node in super::resolution_facts::walk(root) {
        let mut target = None;
        match node.kind_name() {
            "variable_declarator" => {
                let pattern = node.child_by_field_name("name");
                let value = node.child_by_field_name("value");
                if let Some(pattern) = pattern.filter(|p| p.kind_name() == "object_pattern")
                    && !value.is_some_and(|v| js_value_is_require(v, source))
                {
                    js_collect_pattern_idents(pattern, source, &mut names);
                    if let Some(value) = value.filter(|v| v.kind_name() == "identifier") {
                        receivers.insert(read_text(value, source));
                    }
                }
                if node
                    .parent()
                    .is_some_and(|p| p.kind_name() == "variable_declaration")
                    && value.is_some()
                {
                    target = pattern;
                }
            }
            "assignment_expression" | "augmented_assignment_expression" => {
                target = node.child_by_field_name("left");
            }
            "update_expression" => target = node.child_by_field_name("argument"),
            "for_in_statement" => {
                let kind = node.child_by_field_name("kind");
                if kind.is_none_or(|k| k.kind_name() == "var") {
                    target = node.child_by_field_name("left");
                }
            }
            _ => {}
        }
        if let Some(target) = target {
            let lp = (node.kind_name() == "for_in_statement").then_some(node);
            potential_writes.push((target, lp));
        }
    }
    let mut writes = TsAliasWrites::new();
    if !names.is_empty() {
        for (target, lp) in potential_writes {
            let mut idents = vec![];
            ts_written_identifiers(target, &mut idents);
            for ident in idents {
                let name = read_text(ident, source);
                if names.contains(&name) || receivers.contains(&name) {
                    writes.entry(name).or_default().push(lp.unwrap_or(ident));
                }
            }
        }
    }
    (names, writes)
}

/// `_ts_destructured_call_binding` (Graphify 0.9.124, #5612): for a call of
/// `name` bound by `const { ..., key: name } = param` directly in `block`
/// (one such binding, unannotated, the receiver a required parameter
/// annotated with a named object type of this file or a named import, or
/// merged interfaces), `(end byte of the declarator, member, type name,
/// imported)`; `None` when the alias or the receiver may be written in the
/// scope binding it.
pub fn ts_destructured_call_binding<'t>(
    block: Node<'t>,
    name: &str,
    source: &[u8],
    bindings: &mut JsReceiverBindings,
    writes: &TsAliasWrites<'t>,
    class_types: &dyn Fn(&str) -> bool,
) -> Option<(usize, String, String, bool)> {
    let mut matches = vec![];
    for declaration in named(block) {
        let kind = declaration.child_by_field_name("kind");
        if declaration.kind_name() != "lexical_declaration"
            || kind.is_none_or(|k| k.kind_name() != "const")
        {
            continue;
        }
        for declarator in named(declaration) {
            let pattern = declarator.child_by_field_name("name");
            let value = declarator.child_by_field_name("value");
            let (Some(pattern), Some(value)) = (pattern, value) else {
                continue;
            };
            if pattern.kind_name() != "object_pattern"
                || pattern.has_error()
                || declarator.child_by_field_name("type").is_some()
                || value.kind_name() != "identifier"
            {
                continue;
            }
            for property in named(pattern) {
                if let Some((local, key)) = ts_destructured_name(property, source)
                    && local == name
                {
                    matches.push((declarator.end_byte(), value, key));
                }
            }
        }
    }
    let [(end_byte, receiver, member)] = matches.as_slice() else {
        return None;
    };
    let annotation = ts_parameter_annotation(*receiver, source, bindings)?;
    let (type_name, imported) = ts_named_receiver_type_with(annotation, source, class_types, true)?;
    let receiver_name = read_text(*receiver, source);
    let receiver_scope = bindings.binding_scope(*receiver, &receiver_name, source);
    for (ident_name, scope) in [
        (name, Some(block)),
        (receiver_name.as_str(), receiver_scope),
    ] {
        for write in writes.get(ident_name).into_iter().flatten() {
            let mut write_scope = bindings.binding_scope(*write, ident_name, source);
            // The lexical index stops at switch bodies: a write enclosed
            // there may reach the binding.
            while let Some(s) = write_scope.filter(|s| s.kind_name() == "switch_body") {
                write_scope = bindings.binding_scope(s, ident_name, source);
            }
            if write_scope == scope {
                return None;
            }
        }
    }
    Some((*end_byte, member.clone(), type_name, imported))
}

/// `_ts_required_direct_methods` (Graphify 0.9.124, #5612): the
/// unambiguous, required callable members with identifier keys of the
/// given bodies (methods; function-typed properties of an object alias),
/// in declaration order; empty when a body has errors or, across merged
/// bodies, a key could overlap another.
pub fn ts_required_direct_methods<'t>(
    bodies: &[Node<'t>],
    source: &[u8],
) -> Vec<(String, Node<'t>)> {
    let mut members: Vec<(String, Option<Node<'t>>)> = vec![];
    let set = |members: &mut Vec<(String, Option<Node<'t>>)>, name: String, v| match members
        .iter_mut()
        .find(|(n, _)| *n == name)
    {
        Some(slot) => slot.1 = v,
        None => members.push((name, v)),
    };
    for body in bodies {
        if body.has_error() {
            return vec![];
        }
        for member in named(*body) {
            let Some(mut ident) = member.child_by_field_name("name") else {
                continue;
            };
            if ident.kind_name() == "computed_property_name" {
                let key = named(ident).into_iter().find(|c| !c.is_extra());
                match key.filter(|k| matches!(k.kind_name(), "string" | "number")) {
                    Some(key) => ident = key,
                    None => {
                        // A dynamic key could overlap an identifier in
                        // another block.
                        if bodies.len() > 1 {
                            return vec![];
                        }
                        continue;
                    }
                }
            }
            if ident.kind_name() == "string"
                && !named(ident)
                    .iter()
                    .any(|c| c.kind_name() == "escape_sequence")
            {
                // A literal spelling can duplicate an identifier-keyed method.
                let text = read_text(ident, source);
                let inner = text
                    .get(1..text.len().saturating_sub(1))
                    .unwrap_or_default()
                    .to_string();
                set(&mut members, inner, None);
            } else if ident.kind_name() == "property_identifier" {
                let name = read_text(ident, source);
                let required = !members.iter().any(|(n, _)| *n == name)
                    && !children(member)
                        .iter()
                        .any(|c| matches!(c.kind_name(), "?" | "get" | "set"))
                    && (member.kind_name() == "method_signature"
                        || (body.kind_name() == "object_type"
                            && super::engine::ts_function_property(member)));
                set(&mut members, name, required.then_some(member));
            } else if bodies.len() > 1 && ident.kind_name() == "string" {
                // An escaped key could also overlap an identifier in
                // another block.
                return vec![];
            }
        }
    }
    members
        .into_iter()
        .filter_map(|(name, member)| Some((name, member?)))
        .collect()
}

/// `_ts_property_shape` (Graphify 0.9.123, 809666e5): only the explicitly
/// declared properties of an object type and their lexical type origins:
/// `{name: [optional, shape]}`, or `[type name, imported]` for a named
/// type. Depth limit 8.
pub fn ts_property_shape(
    node: Option<Node<'_>>,
    source: &[u8],
    object_literal_type: &dyn Fn(Node<'_>) -> bool,
    class_types: &dyn Fn(&str) -> bool,
    depth: usize,
) -> Option<Value> {
    let node = node?;
    if depth >= 8 {
        return None;
    }
    if node.kind_name() == "type_identifier" {
        return ts_named_receiver_type(node, source, class_types)
            .map(|(name, imported)| json!([name, imported]));
    }
    let body = if node.kind_name() == "interface_body" {
        Some(node)
    } else {
        ts_object_literal_type(node, source).filter(|b| object_literal_type(*b))
    };
    let body = body.filter(|b| !b.has_error())?;
    let mut properties = serde_json::Map::new();
    let mut seen = BTreeSet::new();
    for member in named(body) {
        let Some(ident) = member
            .child_by_field_name("name")
            .filter(|i| i.kind_name() == "property_identifier")
        else {
            continue;
        };
        let name = read_text(ident, source);
        if !seen.insert(name.clone()) {
            properties.shift_remove(&name);
            continue;
        }
        let annotation = if member.kind_name() == "property_signature" {
            member.child_by_field_name("type")
        } else {
            None
        };
        let Some(annotation) = annotation else {
            continue;
        };
        let value = named(annotation).into_iter().find(|c| !c.is_extra());
        if let Some(shape) =
            ts_property_shape(value, source, object_literal_type, class_types, depth + 1)
        {
            let optional = children(member).iter().any(|c| c.kind_name() == "?");
            properties.insert(name, json!([optional, shape]));
        }
    }
    (!properties.is_empty()).then(|| Value::Object(properties))
}

/// `_ts_receiver_property_path` (Graphify 0.9.123, 809666e5): a dotted
/// receiver path `base.a.b!` read from the AST, as the base identifier and
/// `[property, asserted]` hops (at most 8).
///
/// `guarded` (Graphify 0.9.126, 3f072acc, #5655): the call itself is an
/// optional call (`a.b?.c()`), which guards the last receiver; an optional
/// member access `obj?.prop` guards `obj` the same way, so an optional
/// property is followed when each optional hop is asserted or guarded.
pub fn ts_receiver_property_path<'t>(
    receiver: Node<'t>,
    source: &[u8],
    mut guarded: bool,
) -> Option<(Node<'t>, Vec<(String, bool)>)> {
    let mut properties = vec![];
    let mut receiver = Some(receiver);
    while let Some(mut r) = receiver {
        if properties.len() >= 8 {
            break;
        }
        let asserted = r.kind_name() == "non_null_expression";
        if asserted {
            match named(r).into_iter().find(|c| !c.is_extra()) {
                Some(inner) => r = inner,
                None => break,
            }
        }
        if r.kind_name() == "identifier" && !(asserted || guarded) && !properties.is_empty() {
            properties.reverse();
            return Some((r, properties));
        }
        if r.kind_name() != "member_expression" {
            break;
        }
        let Some(name) = r
            .child_by_field_name("property")
            .filter(|n| n.kind_name() == "property_identifier")
        else {
            break;
        };
        properties.push((read_text(name, source), asserted || guarded));
        // `obj?.prop` guards `obj`, the next receiver in this reverse walk.
        guarded = r.child_by_field_name("optional_chain").is_some();
        receiver = r.child_by_field_name("object");
    }
    None
}

/// `_ts_pick_property` (Graphify 0.9.123, 809666e5): the picked type of a
/// `Pick<T, "a" | "b">` of plain string literal keys that names `member`.
pub fn ts_pick_property<'t>(node: Node<'t>, member: &str, source: &[u8]) -> Option<Node<'t>> {
    let types = node
        .child_by_field_name("type_arguments")
        .map(|a| {
            named(a)
                .into_iter()
                .filter(|c| !c.is_extra())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let [picked, keys] = types.as_slice() else {
        return None;
    };
    let mut pending = vec![*keys];
    let mut selected = false;
    while let Some(key) = pending.pop() {
        if key.kind_name() == "union_type" {
            pending.extend(named(key).into_iter().filter(|c| !c.is_extra()));
            continue;
        }
        let literal = named(key).into_iter().find(|c| !c.is_extra());
        let literal =
            literal.filter(|l| key.kind_name() == "literal_type" && l.kind_name() == "string")?;
        // Escaped keys need evaluation; keep this syntactic lookup exact.
        if named(literal)
            .iter()
            .any(|c| c.kind_name() == "escape_sequence")
        {
            return None;
        }
        let text = read_text(literal, source);
        selected |= text.get(1..text.len().saturating_sub(1)) == Some(member);
    }
    selected.then_some(*picked)
}
