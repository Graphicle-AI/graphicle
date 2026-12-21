// Adapted from Graphify 0.9.132 (2229fd58), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/engine.py
//! C++ lexical facts the member-call resolver reads back (Graphify 0.9.105,
//! ae55b5b2; 0.9.106, 988389ce, f724030c, 6edd017f, 8bc5d1a7, 0bea08b2,
//! a0e5ad6f, 1e4077fb).
//!
//! A class records its fields' declared types, where each field is declared,
//! and its literal bases and member names. A file records its type, alias,
//! namespace and `using` declarations with their lexical extent, and the
//! byte at which each top-level `#include` sits. A member call records its
//! receiver chain and, for a local receiver, the binding's declared type and
//! scope. None of this is compiler lookup: a dependent or unsupported type
//! stays unknown, and the resolver then emits nothing.
use super::{base::read_text, engine_types::*};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::Node;

/// `_cpp_is_header_guard`: a whole-file `#ifndef NAME` / `#define NAME`
/// wrapper, and nothing else.
pub fn cpp_is_header_guard(node: Node<'_>, source: &[u8]) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    if node.kind_name() != "preproc_ifdef"
        || parent.kind_name() != "translation_unit"
        || node.child(0).is_none_or(|c| c.kind_name() != "#ifndef")
    {
        return false;
    }
    let siblings = named(parent)
        .into_iter()
        .filter(|n| n.kind_name() != "comment")
        .collect::<Vec<_>>();
    let contents = named(node)
        .into_iter()
        .filter(|n| n.kind_name() != "comment")
        .collect::<Vec<_>>();
    if siblings != [node]
        || contents.len() < 2
        || contents[1].kind_name() != "preproc_def"
        || contents.iter().any(|n| {
            matches!(
                n.kind_name(),
                "preproc_else" | "preproc_elif" | "preproc_elifdef"
            )
        })
    {
        return false;
    }
    let (Some(name), Some(define)) = (
        node.child_by_field_name("name"),
        contents[1].child_by_field_name("name"),
    ) else {
        return false;
    };
    if read_text(name, source) != read_text(define, source) {
        return false;
    }
    !read_text(node, source)
        .lines()
        .any(|line| line.replace([' ', '\t'], "").starts_with("#undef"))
}

/// `_cpp_lookup_scope`: the lexical scope of a node. An unnamed namespace is
/// a barrier written `(anonymous)`; an unnamed class makes the scope unknown.
pub fn cpp_lookup_scope(node: Node<'_>, source: &[u8]) -> String {
    let mut parents = vec![];
    let mut parent = node.parent();
    while let Some(p) = parent {
        if matches!(
            p.kind_name(),
            "namespace_definition" | "class_specifier" | "struct_specifier"
        ) {
            match p.child_by_field_name("name") {
                Some(part) => parents.push(read_text(part, source)),
                None if p.kind_name() != "namespace_definition" => return String::new(),
                None => parents.push("(anonymous)".to_string()),
            }
        }
        parent = p.parent();
    }
    parents.reverse();
    parents.join("::")
}

/// `_cpp_type_is_dependent`: whether a type names a template parameter in
/// scope, directly or in a template argument; a concrete qualified name is
/// not dependent.
pub fn cpp_type_is_dependent(node: Node<'_>, source: &[u8]) -> bool {
    let parameters = cpp_type_parameters_in_scope(node, source);
    if parameters.is_empty() {
        return false;
    }
    let mut pending = vec![node];
    while let Some(current) = pending.pop() {
        match current.kind_name() {
            "qualified_identifier" => {
                if let Some(scope) = current.child_by_field_name("scope") {
                    pending.push(scope);
                }
                if let Some(arguments) = current
                    .child_by_field_name("name")
                    .filter(|n| n.kind_name() == "template_type")
                    .and_then(|n| n.child_by_field_name("arguments"))
                {
                    pending.push(arguments);
                }
            }
            "type_identifier" | "namespace_identifier"
                if parameters.contains(&read_text(current, source)) =>
            {
                return true;
            }
            _ => pending.extend(named(current)),
        }
    }
    false
}

/// `_cpp_declared_receiver_type`: a declaration's type with its
/// qualification and pointer shape (`ns::Foo*`); a dependent or unsupported
/// declaration is unknown (`""`).
pub fn cpp_declared_receiver_type(node: Node<'_>, declarator: Node<'_>, source: &[u8]) -> String {
    let Some(type_node) = node.child_by_field_name("type").filter(|t| {
        matches!(
            t.kind_name(),
            "type_identifier" | "qualified_identifier" | "template_type"
        )
    }) else {
        return String::new();
    };
    let mut name = read_text(type_node, source);
    if cpp_type_is_dependent(type_node, source) {
        return String::new();
    }
    let mut current = Some(declarator);
    while let Some(d) =
        current.filter(|d| !matches!(d.kind_name(), "identifier" | "field_identifier"))
    {
        match d.kind_name() {
            "pointer_declarator" => name.push('*'),
            "reference_declarator" | "init_declarator" => {}
            _ => return String::new(),
        }
        let mut inner = d.child_by_field_name("declarator");
        if inner.is_none() && d.kind_name() == "reference_declarator" {
            inner = named(d)
                .into_iter()
                .find(|c| c.kind_name() != "type_qualifier");
        }
        current = inner;
    }
    if current.is_some() {
        name
    } else {
        String::new()
    }
}

/// `_cpp_call_name`: a template argument list picks a specialization, not
/// the member's name.
pub fn cpp_call_name(node: Node<'_>, source: &[u8]) -> Option<String> {
    let mut node = Some(node);
    while let Some(n) = node.filter(|n| {
        matches!(
            n.kind_name(),
            "template_method" | "template_function" | "dependent_name"
        )
    }) {
        node = n
            .child_by_field_name("name")
            .or_else(|| named(n).into_iter().next());
    }
    node.map(|n| read_text(n, source))
}

/// `_cpp_receiver_chain`: `(receiver or member, following operator)` pairs of
/// an access chain, `a.b->c()` giving `[["a", "."], ["b", "->"]]`; any other
/// receiver shape gives an empty chain.
pub fn cpp_receiver_chain(node: Node<'_>, source: &[u8]) -> Vec<(String, String)> {
    let mut members: Vec<String> = vec![];
    let mut operators: Vec<String> = vec![];
    let mut node = Some(node);
    while let Some(n) = node {
        match n.kind_name() {
            "parenthesized_expression" if named(n).len() == 1 => {
                node = named(n).into_iter().next();
            }
            "field_expression" => {
                let (Some(field), Some(operator)) = (
                    n.child_by_field_name("field"),
                    n.child_by_field_name("operator"),
                ) else {
                    return vec![];
                };
                if field.kind_name() != "field_identifier"
                    && (!members.is_empty()
                        || !matches!(field.kind_name(), "template_method" | "dependent_name"))
                {
                    return vec![];
                }
                let Some(name) = cpp_call_name(field, source).filter(|s| !s.is_empty()) else {
                    return vec![];
                };
                members.push(name);
                operators.push(read_text(operator, source));
                node = n.child_by_field_name("argument");
            }
            "identifier" | "this" => {
                members.push(read_text(n, source));
                return members[1..]
                    .iter()
                    .rev()
                    .cloned()
                    .zip(operators.into_iter().rev())
                    .collect();
            }
            _ => return vec![],
        }
    }
    vec![]
}

static USING: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"^using\s+(namespace\s+)?((?:::)?[A-Za-z_]\w*(?:::[A-Za-z_]\w*)*)\s*;$")
        .unwrap()
});

/// A file's persisted lookup facts: its type declarations, and the byte and
/// written path of each top-level `#include`, keyed by 1-based line.
pub struct CppResolutionFacts {
    pub bindings: Vec<Value>,
    pub includes: BTreeMap<String, usize>,
    pub include_paths: BTreeMap<String, String>,
}

/// `_cpp_resolution_facts`: every class, alias, namespace and `using`
/// declaration with its lexical scope and extent. An alias whose target is
/// unsupported (dependent, conditional) is still recorded, so it shadows an
/// outer name instead of letting the lookup fall through to it.
pub fn cpp_resolution_facts(root: Node<'_>, source: &[u8]) -> CppResolutionFacts {
    let mut facts = CppResolutionFacts {
        bindings: vec![],
        includes: BTreeMap::new(),
        include_paths: BTreeMap::new(),
    };
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        pending.extend(named(node).into_iter().rev());
        if node.kind_name() == "preproc_include" {
            let mut parent = node.parent();
            while let Some(p) = parent.filter(|p| {
                !matches!(
                    p.kind_name(),
                    "namespace_definition"
                        | "class_specifier"
                        | "struct_specifier"
                        | "union_specifier"
                        | "function_definition"
                        | "compound_statement"
                )
            }) {
                parent = p.parent();
            }
            if parent.is_some() {
                continue;
            }
            let line = (node.start_position().row + 1).to_string();
            facts.includes.insert(line.clone(), node.start_byte());
            if let Some(path) = node
                .child_by_field_name("path")
                .filter(|p| p.kind_name() == "string_literal")
            {
                let text = read_text(path, source);
                let chars = text.chars().collect::<Vec<_>>();
                let inner = if chars.len() >= 2 {
                    chars[1..chars.len() - 1].iter().collect()
                } else {
                    String::new()
                };
                facts.include_paths.insert(line, inner);
            }
        }
        let kind = node.kind_name();
        if !matches!(
            kind,
            "alias_declaration"
                | "type_definition"
                | "class_specifier"
                | "struct_specifier"
                | "union_specifier"
                | "using_declaration"
                | "namespace_definition"
                | "namespace_alias_definition"
        ) {
            continue;
        }
        let scope = cpp_lookup_scope(node, source);
        let mut parent = node.parent();
        let mut block: Option<Node<'_>> = None;
        let mut dependent = false;
        let mut conditional = false;
        while let Some(p) = parent {
            if p.kind_name() == "template_declaration" {
                dependent = true;
            }
            if p.kind_name() == "namespace_definition" && p.child_by_field_name("name").is_none() {
                dependent = true;
            }
            if matches!(
                p.kind_name(),
                "preproc_if" | "preproc_ifdef" | "preproc_else" | "preproc_elif"
            ) {
                conditional = conditional || !cpp_is_header_guard(p, source);
            }
            if block.is_none()
                && matches!(
                    p.kind_name(),
                    "compound_statement"
                        | "for_statement"
                        | "for_range_loop"
                        | "if_statement"
                        | "switch_statement"
                        | "catch_clause"
                        | "lambda_expression"
                )
            {
                block = Some(p);
            }
            parent = p.parent();
        }
        let mut alias = matches!(
            kind,
            "alias_declaration" | "type_definition" | "namespace_alias_definition"
        );
        let mut directive = false;
        // (name, alias target)
        let mut names: Vec<(String, String)> = vec![];
        let name_node = node.child_by_field_name("name");
        if let Some(n) = name_node {
            names.push((read_text(n, source), String::new()));
        } else {
            names.push((String::new(), String::new()));
        }
        if kind == "namespace_definition" && name_node.is_some() {
            let parts = names[0]
                .0
                .split("::")
                .map(str::to_string)
                .collect::<Vec<_>>();
            names = (0..parts.len())
                .map(|i| (parts[..=i].join("::"), String::new()))
                .collect();
        }
        if kind == "using_declaration" {
            let text = read_text(node, source);
            let Some(using) = USING.captures(&text) else {
                continue;
            };
            directive = using.get(1).is_some();
            let target = using[2].to_string();
            let name = if directive {
                "*".to_string()
            } else {
                target.rsplit("::").next().unwrap_or("").to_string()
            };
            names = vec![(name, target)];
            alias = !directive;
        }
        if alias && kind != "namespace_alias_definition" {
            let type_node = node.child_by_field_name("type");
            let target = match type_node {
                Some(t) if !dependent => read_text(t, source),
                _ => String::new(),
            };
            if kind == "alias_declaration" {
                names = vec![(
                    name_node.map(|n| read_text(n, source)).unwrap_or_default(),
                    target,
                )];
            } else {
                names = vec![];
                let mut cursor = node.walk();
                for declarator in node.children_by_field_name("declarator", &mut cursor) {
                    let mut current = Some(declarator);
                    let mut suffix = String::new();
                    while let Some(c) = current.filter(|c| c.kind_name() != "type_identifier") {
                        if c.kind_name() == "pointer_declarator" {
                            suffix.push('*');
                        } else if c.kind_name() != "reference_declarator" {
                            current = None;
                            break;
                        }
                        current = c.child_by_field_name("declarator");
                    }
                    if let Some(name) =
                        cpp_declarator_type_name(declarator, source).filter(|n| !n.is_empty())
                    {
                        let original = type_node.and_then(|t| t.child_by_field_name("name"));
                        if original.is_some_and(|o| read_text(o, source) == name) {
                            continue;
                        }
                        let value = if current.is_some() && !target.is_empty() {
                            format!("{target}{suffix}")
                        } else {
                            String::new()
                        };
                        names.push((name, value));
                    }
                }
            }
        }
        for (name, target) in names {
            if name.is_empty() || (name.contains("::") && kind != "namespace_definition") {
                continue;
            }
            let binding = json!({
                "name": name,
                "scope": scope,
                "target": if alias && conditional { String::new() } else { target },
                "alias": alias,
                "complete": matches!(kind, "class_specifier" | "struct_specifier" | "union_specifier")
                    && node.child_by_field_name("body").is_some(),
                "directive": directive,
                "namespace": kind == "namespace_definition",
                "start": node.start_byte(),
                "end": block.map_or(source.len(), |b| b.end_byte()),
                "local": block.is_some(),
                "block": block.map_or(0, |b| b.start_byte()),
            });
            facts.bindings.push(binding.clone());
            // An unnamed namespace implicitly exposes its declarations in
            // its parent.
            let mut projected = scope.clone();
            while block.is_none()
                && !directive
                && projected.rsplit("::").next() == Some("(anonymous)")
            {
                projected = projected
                    .rsplit_once("::")
                    .map_or(String::new(), |(head, _)| head.to_string());
                let mut implicit = binding.clone();
                implicit["scope"] = json!(projected);
                implicit["target"] = json!("");
                implicit["alias"] = json!(true);
                implicit["complete"] = json!(false);
                implicit["namespace"] = json!(false);
                implicit["implicit_anonymous"] = json!(true);
                facts.bindings.push(implicit);
            }
        }
    }
    facts
}

/// `_cpp_class_lookup_facts`: a class's literal bases (with whether each is
/// virtual) and every member name it declares, which hides a base's member
/// of that name. `methods` counts the distinct declarators of each member
/// function name, so an overload set is not one method.
pub fn cpp_class_lookup_facts(node: Node<'_>, source: &[u8]) -> Value {
    static USING_NAME: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"([A-Za-z_]\w*)\s*;\s*$").unwrap());
    let mut bases = vec![];
    let mut members: BTreeSet<String> = BTreeSet::new();
    let mut signatures: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    if let Some(clause) = named(node)
        .into_iter()
        .find(|c| c.kind_name() == "base_class_clause")
    {
        let mut is_virtual = false;
        for child in children(clause) {
            match child.kind_name() {
                "virtual" => is_virtual = true,
                "," => is_virtual = false,
                "access_specifier" => {}
                _ if child.is_named() => bases.push(json!({
                    "type": read_text(child, source),
                    "position": child.start_byte(),
                    "virtual": is_virtual,
                })),
                _ => {}
            }
        }
    }
    let mut pending: Vec<(Node<'_>, bool)> = node
        .child_by_field_name("body")
        .map(|b| named(b).into_iter().map(|c| (c, false)).collect())
        .unwrap_or_default();
    while let Some((member, unsupported)) = pending.pop() {
        if member.kind_name().starts_with("preproc_")
            || member.kind_name() == "template_declaration"
        {
            pending.extend(named(member).into_iter().map(|c| (c, true)));
            continue;
        }
        if let Some(name) = member.child_by_field_name("name")
            && matches!(
                member.kind_name(),
                "alias_declaration"
                    | "class_specifier"
                    | "struct_specifier"
                    | "union_specifier"
                    | "enum_specifier"
            )
        {
            members.insert(read_text(name, source));
        }
        let nested_type = member.child_by_field_name("type");
        if let Some(name) = nested_type
            .filter(|t| {
                matches!(
                    t.kind_name(),
                    "class_specifier" | "struct_specifier" | "union_specifier" | "enum_specifier"
                )
            })
            .and_then(|t| t.child_by_field_name("name"))
        {
            members.insert(read_text(name, source));
        }
        let union = if member.kind_name() == "union_specifier" {
            Some(member)
        } else {
            nested_type
        };
        if let Some(body) = union
            .filter(|u| {
                u.kind_name() == "union_specifier" && u.child_by_field_name("name").is_none()
            })
            .and_then(|u| u.child_by_field_name("body"))
        {
            pending.extend(named(body).into_iter().map(|c| (c, true)));
        }
        let enumeration = if member.kind_name() == "enum_specifier" {
            Some(member)
        } else {
            nested_type
        };
        if let Some(e) = enumeration.filter(|e| {
            e.kind_name() == "enum_specifier"
                && !children(*e)
                    .iter()
                    .any(|c| matches!(c.kind_name(), "class" | "struct"))
        }) && let Some(body) = e.child_by_field_name("body")
        {
            for enumerator in named(body) {
                if let Some(name) = enumerator.child_by_field_name("name") {
                    members.insert(read_text(name, source));
                }
            }
        }
        if member.kind_name() == "using_declaration"
            && let Some(m) = USING_NAME.captures(&read_text(member, source))
        {
            members.insert(m[1].to_string());
        }
        let mut cursor = member.walk();
        for declarator in member.children_by_field_name("declarator", &mut cursor) {
            let mut current = Some(declarator);
            let mut function = None;
            while let Some(c) = current.filter(|c| {
                !matches!(
                    c.kind_name(),
                    "identifier" | "field_identifier" | "type_identifier"
                )
            }) {
                if c.kind_name() == "function_declarator" {
                    function = Some(c);
                }
                let mut inner = c.child_by_field_name("declarator");
                if inner.is_none()
                    && matches!(
                        c.kind_name(),
                        "parenthesized_declarator" | "reference_declarator"
                    )
                {
                    inner = named(c)
                        .into_iter()
                        .find(|n| n.kind_name() != "type_qualifier");
                }
                current = inner;
            }
            let Some(current) = current else { continue };
            let name = read_text(current, source);
            members.insert(name.clone());
            if let Some(function) = function
                && !unsupported
                && function.child_by_field_name("declarator") == Some(current)
            {
                signatures
                    .entry(name)
                    .or_default()
                    .insert(read_text(function, source));
            }
        }
    }
    let methods = signatures
        .into_iter()
        .map(|(name, values)| (name, json!(values.len())))
        .collect::<serde_json::Map<_, _>>();
    json!({"bases": bases, "members": members, "methods": methods})
}

/// `_cpp_class_fields`: each field's declared type (`""` when unknown or
/// declared twice with different types), and the byte each is declared at.
pub fn cpp_class_fields(
    node: Node<'_>,
    source: &[u8],
    positions: &mut BTreeMap<String, usize>,
) -> BTreeMap<String, String> {
    let mut fields: BTreeMap<String, String> = BTreeMap::new();
    if let Some(body) = node.child_by_field_name("body") {
        for field in named(body) {
            if field.kind_name() != "field_declaration" {
                continue;
            }
            let mut cursor = field.walk();
            for declarator in field.children_by_field_name("declarator", &mut cursor) {
                if let Some(name) =
                    super::engine_declarator::cpp_declarator_name(declarator, source)
                        .filter(|n| !n.is_empty())
                {
                    let value = cpp_declared_receiver_type(field, declarator, source);
                    let kept = match fields.get(&name) {
                        Some(previous) if *previous != value => String::new(),
                        _ => value,
                    };
                    fields.insert(name.clone(), kept);
                    positions.insert(name, declarator.start_byte());
                }
            }
        }
    }
    fields
}

/// One lexical binding of a C++ local or parameter.
#[derive(Clone, Debug)]
pub struct CppBinding {
    pub start: usize,
    pub end: usize,
    /// The declared type, `""` when unknown.
    pub declared: String,
    /// The lookup scope the declaration sits in.
    pub scope: String,
    pub qualified: String,
    pub dependent: bool,
}

/// `_cpp_local_binding_ranges` (Graphify 0.9.101, 0.9.105 to 0.9.106): the
/// byte ranges in which each named local or parameter of a C++ function is
/// in scope, with its declared type. A call of such a name is a local
/// callable value, not a corpus function.
pub fn cpp_local_binding_ranges(
    body: Node<'_>,
    source: &[u8],
) -> BTreeMap<String, Vec<CppBinding>> {
    const SCOPES: [&str; 8] = [
        "compound_statement",
        "for_statement",
        "for_range_loop",
        "if_statement",
        "switch_statement",
        "catch_clause",
        "function_definition",
        "lambda_expression",
    ];
    let mut ranges: BTreeMap<String, Vec<CppBinding>> = BTreeMap::new();
    let mut stack = vec![body];
    if let Some(function) = body
        .parent()
        .filter(|f| f.kind_name() == "function_definition")
    {
        if let Some(declarator) = function.child_by_field_name("declarator") {
            stack.push(declarator);
        }
        // The member-initializer list is walked with this function's table,
        // so names it declares are bound here too (Graphify 0.9.131, #6131).
        stack.extend(
            children(function)
                .into_iter()
                .filter(|c| c.kind_name() == "field_initializer_list"),
        );
    }
    while let Some(node) = stack.pop() {
        if matches!(
            node.kind_name(),
            "class_specifier" | "struct_specifier" | "function_definition"
        ) {
            continue;
        }
        if matches!(
            node.kind_name(),
            "declaration"
                | "parameter_declaration"
                | "optional_parameter_declaration"
                | "lambda_capture_initializer"
        ) {
            let mut scope = node.parent();
            while let Some(s) = scope.filter(|s| !SCOPES.contains(&s.kind_name())) {
                scope = s.parent();
            }
            if let Some(scope) = scope {
                let field = if node.kind_name() == "lambda_capture_initializer" {
                    "left"
                } else {
                    "declarator"
                };
                let mut cursor = node.walk();
                for declarator in node.children_by_field_name(field, &mut cursor) {
                    if let Some(name) =
                        super::engine_declarator::cpp_declarator_name(declarator, source)
                            .filter(|n| !n.is_empty())
                    {
                        let dependent = node.child_by_field_name("type").is_some_and(|t| {
                            t.kind_name() == "dependent_type" || cpp_type_is_dependent(t, source)
                        });
                        let qualified = super::engine_scope::cpp_qualified_name(node, "", source);
                        ranges.entry(name).or_default().push(CppBinding {
                            start: declarator.start_byte(),
                            end: scope.end_byte(),
                            declared: cpp_declared_receiver_type(node, declarator, source),
                            scope: cpp_lookup_scope(node, source),
                            qualified: qualified.trim_end_matches(':').to_string(),
                            dependent,
                        });
                    }
                }
            }
        }
        stack.extend(named(node));
    }
    ranges
}

/// True when an ancestor of `node` hides its identity from a plain
/// declaration fold: a conditional (`#if`, other than a whole-file header
/// guard) or one of `kinds`.
fn cpp_enclosed_by(node: Node<'_>, source: &[u8], kinds: &[&str]) -> bool {
    let mut parent = node.parent();
    while let Some(p) = parent {
        let kind = p.kind_name();
        if (kind.starts_with("preproc_") && !cpp_is_header_guard(p, source))
            || kinds.contains(&kind)
        {
            return true;
        }
        parent = p.parent();
    }
    false
}

/// The `_cpp_class_kind` of a class or struct (Graphify 0.9.106, dd8a3148):
/// `definition` or `forward` for a plain named one at namespace scope, else
/// `unsafe`. A second declaration under the same id in one file is unsafe.
pub fn cpp_class_kind(node: Node<'_>, qualified: &str, seen: bool, source: &[u8]) -> &'static str {
    let safe = matches!(node.kind_name(), "class_specifier" | "struct_specifier")
        && node
            .child_by_field_name("name")
            .is_some_and(|n| n.kind_name() == "type_identifier")
        && !qualified.is_empty()
        && !node.has_error()
        && !seen
        && !cpp_enclosed_by(
            node,
            source,
            &[
                "template_declaration",
                "function_definition",
                "lambda_expression",
                "class_specifier",
                "struct_specifier",
                "union_specifier",
            ],
        );
    match (safe, node.child_by_field_name("body").is_some()) {
        (false, _) => "unsafe",
        (true, true) => "definition",
        (true, false) => "forward",
    }
}

/// Python's `str.isidentifier`, near enough for a C++ member name.
fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c == '_' || c.is_alphabetic())
        && chars.all(|c| c == '_' || c.is_alphanumeric())
}

/// `_cpp_member_record` (Graphify 0.9.106, c7141279, ec499786): the literal
/// facts of a member declaration or definition. Only a zero-argument member
/// whose return and qualifiers are plain syntax gets a `signature`; anything
/// else stays a record without one, which keeps the member ambiguous.
pub fn cpp_member_record(node: Node<'_>, declarator: Node<'_>, name: &str, source: &[u8]) -> Value {
    let mut function = Some(declarator);
    while let Some(f) =
        function.filter(|f| matches!(f.kind_name(), "pointer_declarator" | "reference_declarator"))
    {
        function = f.child_by_field_name("declarator").or_else(|| {
            named(f).into_iter().find(|n| {
                matches!(
                    n.kind_name(),
                    "function_declarator" | "pointer_declarator" | "reference_declarator"
                )
            })
        });
    }
    let parameters = function.and_then(|f| f.child_by_field_name("parameters"));
    let zero_args = parameters.is_some_and(|p| named(p).iter().all(|n| n.kind_name() == "comment"));
    let kind = if node.kind_name() == "function_definition" {
        "definition"
    } else {
        "declaration"
    };
    let mut record = json!({
        "qualified": super::engine_scope::cpp_qualified_name(node, name, source),
        "kind": kind,
        "zero_args": zero_args,
        "signature": null,
        "source_location": format!("L{}", declarator.start_position().row + 1),
    });
    let type_node = node.child_by_field_name("type");
    let leaf = name.rsplit("::").next().unwrap_or(name);
    let safe = zero_args
        && type_node.is_some()
        && !node.has_error()
        && is_identifier(leaf)
        && node.child_by_field_name("default_value").is_none()
        && (node.kind_name() != "function_definition"
            || node.child_by_field_name("body").is_some())
        && !cpp_enclosed_by(
            node,
            source,
            &[
                "template_declaration",
                "function_definition",
                "lambda_expression",
            ],
        );
    let (Some(function), Some(parameters), Some(type_node)) = (function, parameters, type_node)
    else {
        return record;
    };
    if !safe || function.kind_name() != "function_declarator" {
        return record;
    }
    let suffix = named(function)
        .into_iter()
        .filter(|n| n.start_byte() >= parameters.end_byte() && n.kind_name() != "comment")
        .collect::<Vec<_>>();
    let prefix = named(node)
        .into_iter()
        .filter(|n| n.end_byte() <= declarator.start_byte() && *n != type_node)
        .collect::<Vec<_>>();
    if suffix.iter().any(|n| {
        !matches!(
            n.kind_name(),
            "type_qualifier" | "ref_qualifier" | "noexcept"
        )
    }) || prefix.iter().any(|n| {
        n.kind_name() != "type_qualifier"
            && !(n.kind_name() == "storage_class_specifier"
                && matches!(
                    read_text(*n, source).as_str(),
                    "static" | "inline" | "constexpr" | "consteval"
                ))
    }) {
        return record;
    }
    let declarator_text =
        String::from_utf8_lossy(&source[declarator.start_byte()..function.start_byte()]);
    record["signature"] = json!({
        "return_type": read_text(type_node, source),
        "return_qualifiers": prefix
            .iter()
            .filter(|n| n.kind_name() == "type_qualifier")
            .map(|n| read_text(*n, source))
            .collect::<Vec<_>>(),
        "return_declarator": declarator_text.trim(),
        "member_qualifiers": suffix.iter().map(|n| read_text(*n, source)).collect::<Vec<_>>(),
    });
    record
}

/// `_cpp_plain_template_parameters`: the names of a template whose
/// parameters are all plain `class T` / `typename T`, else none.
fn cpp_plain_template_parameters(node: Option<Node<'_>>, source: &[u8]) -> Vec<String> {
    let Some(node) = node.filter(|n| n.kind_name() == "template_declaration") else {
        return vec![];
    };
    if named(node)
        .iter()
        .filter(|c| c.kind_name() != "comment")
        .count()
        != 2
    {
        return vec![];
    }
    let mut names = vec![];
    for parameter in node
        .child_by_field_name("parameters")
        .map(named)
        .unwrap_or_default()
    {
        let inner = named(parameter);
        if parameter.kind_name() != "type_parameter_declaration"
            || inner.len() != 1
            || inner[0].kind_name() != "type_identifier"
        {
            return vec![];
        }
        names.push(read_text(inner[0], source));
    }
    let unique = names.iter().collect::<BTreeSet<_>>().len() == names.len();
    if unique { names } else { vec![] }
}

fn compact(node: Node<'_>, source: &[u8]) -> String {
    read_text(node, source).split_whitespace().collect()
}

/// `_cpp_zero_arg_member_signature`: the return type and qualifiers of a
/// parameterless member returning a primitive type, else `None`.
fn cpp_zero_arg_member_signature(node: Node<'_>, source: &[u8]) -> Option<(String, Vec<String>)> {
    let type_node = node
        .child_by_field_name("type")
        .filter(|t| t.kind_name() == "primitive_type")?;
    let declarator = node
        .child_by_field_name("declarator")
        .filter(|d| d.kind_name() == "function_declarator")?;
    if named(node).iter().any(|c| {
        !matches!(
            c.kind_name(),
            "primitive_type" | "function_declarator" | "compound_statement" | "comment"
        )
    }) {
        return None;
    }
    let name = declarator.child_by_field_name("declarator")?;
    let parameters = declarator.child_by_field_name("parameters")?;
    if parameters.named_child_count() > 0 {
        return None;
    }
    let suffix = named(declarator)
        .into_iter()
        .filter(|c| *c != name)
        .collect::<Vec<_>>();
    if suffix.iter().any(|c| {
        !matches!(
            c.kind_name(),
            "parameter_list" | "type_qualifier" | "ref_qualifier" | "noexcept"
        ) || (c.kind_name() == "noexcept" && c.named_child_count() > 0)
    }) {
        return None;
    }
    Some((
        read_text(type_node, source),
        suffix.iter().map(|c| compact(*c, source)).collect(),
    ))
}

/// `_cpp_primary_template_function_name` (Graphify 0.9.106, 7d978cdf): an
/// out-of-line `template<class T> int Box<T>::Get() {}` names `Box::Get`
/// when `Box` is the one same-scope primary template here, its parameters
/// are spelled as the definition's arguments, and it declares exactly one
/// matching parameterless member. Overloads and dependent signatures stay
/// unmatched.
pub fn cpp_primary_template_function_name(
    node: Node<'_>,
    source: &[u8],
    classes: &BTreeMap<String, Vec<Node<'_>>>,
) -> Option<String> {
    let parameters = cpp_plain_template_parameters(node.parent(), source);
    let signature = cpp_zero_arg_member_signature(node, source);
    let (false, Some(signature)) = (parameters.is_empty(), signature) else {
        return None;
    };
    let declarator = node
        .child_by_field_name("declarator")?
        .child_by_field_name("declarator")?;
    if declarator.kind_name() != "qualified_identifier" {
        return None;
    }
    let owner = declarator
        .child_by_field_name("scope")
        .filter(|o| o.kind_name() == "template_type")?;
    let member = declarator
        .child_by_field_name("name")
        .filter(|m| m.kind_name() == "identifier")?;
    let owner_name = owner
        .child_by_field_name("name")
        .filter(|n| n.kind_name() == "type_identifier")?;
    let arguments = owner.child_by_field_name("arguments")?;
    if named(arguments)
        .into_iter()
        .map(|c| compact(c, source))
        .collect::<Vec<_>>()
        != parameters
    {
        return None;
    }
    let name = read_text(owner_name, source);
    let candidates = classes.get(&crate::ids::normalize_id(&name))?;
    let [primary] = candidates[..] else {
        return None;
    };
    let template = primary.parent();
    let scope = node.parent().and_then(|p| p.parent());
    let scope =
        scope.filter(|s| matches!(s.kind_name(), "translation_unit" | "declaration_list"))?;
    let template = template.filter(|t| t.parent() == Some(scope))?;
    if cpp_plain_template_parameters(Some(template), source).len() != parameters.len()
        || primary
            .child_by_field_name("name")
            .map(|n| read_text(n, source))
            .as_deref()
            != Some(name.as_str())
    {
        return None;
    }
    let body = primary.child_by_field_name("body")?;
    let method = read_text(member, source);
    let wanted = crate::ids::normalize_id(&method);
    let mut declarations = vec![];
    for child in named(body) {
        let mut declaration = child;
        while declaration.kind_name() == "template_declaration" {
            match named(declaration).last() {
                Some(last) => declaration = *last,
                None => break,
            }
        }
        for item in declaration.children_by_field_name("declarator", &mut declaration.walk()) {
            let found = super::engine_scope::get_cpp_func_name(item, source).unwrap_or_default();
            if crate::ids::normalize_id(&found) == wanted {
                declarations.push((child, declaration));
            }
        }
    }
    let [(child, declaration)] = declarations[..] else {
        return None;
    };
    if child.kind_name() != "field_declaration"
        || super::engine_scope::get_cpp_func_name(declaration, source).as_deref()
            != Some(method.as_str())
        || cpp_zero_arg_member_signature(declaration, source) != Some(signature)
    {
        return None;
    }
    Some(format!("{name}::{method}"))
}
