// Adapted from Graphify 0.9.128 (b2d70c5c), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/engine.py
// NOTICE.md.
// Upstream: graphify/extractors/engine.py
//! TypeScript properties typed through same-file indexed access to a
//! callable member (`run: Api["run"]`, #5599): such a property is a method
//! of its interface or object type alias. The lookup follows interfaces
//! (and their `extends`), object type aliases and generic arguments, up to
//! 16 nested steps; anything ambiguous is no callable.
use super::base::read_text;
use super::engine_scope::ts_receiver_type_binding;
use super::engine_types::{KindName, named};
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::Node;

/// Bound type parameters: each name to its argument and the environment the
/// argument is read in (`_TsTypeEnv`).
#[derive(Clone, Default)]
pub struct TypeEnv<'t>(BTreeMap<String, (Node<'t>, TypeEnv<'t>)>);

/// What the lookup needs from the extractor: the object type of a value
/// (`ts_object_literal_type` with the Readonly-shadow check) and the class
/// kinds of the grammar.
pub struct Lookup<'a, 't> {
    pub source: &'a [u8],
    pub object_literal_type: &'a dyn Fn(Node<'t>) -> Option<Node<'t>>,
    pub class_types: &'a dyn Fn(&str) -> bool,
}

/// `_ts_unwrap_type`: through type annotations and parentheses holding
/// exactly one named, non-extra child.
pub fn ts_unwrap_type(node: Option<Node<'_>>) -> Option<Node<'_>> {
    let mut node = node;
    while let Some(n) = node
        && matches!(n.kind_name(), "type_annotation" | "parenthesized_type")
    {
        let inner: Vec<_> = named(n).into_iter().filter(|c| !c.is_extra()).collect();
        node = if inner.len() == 1 {
            Some(inner[0])
        } else {
            None
        };
    }
    node
}

/// One decoded escape: text, or a lone UTF-16 surrogate (`Err`), or nothing
/// for an escape a string literal cannot hold.
enum Unit {
    Text(String),
    Surrogate(u32),
}

fn hex(s: &str) -> Option<u32> {
    (!s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| u32::from_str_radix(s, 16).ok())
        .flatten()
}

/// `_ts_decode_escape_unit`.
fn decode_escape_unit(esc: &str) -> Option<Unit> {
    let body = esc.strip_prefix('\\').filter(|b| !b.is_empty())?;
    if matches!(body, "\n" | "\r" | "\r\n" | "\u{2028}" | "\u{2029}") {
        return Some(Unit::Text(String::new()));
    }
    let simple = match body {
        "b" => Some("\u{8}"),
        "f" => Some("\u{c}"),
        "n" => Some("\n"),
        "r" => Some("\r"),
        "t" => Some("\t"),
        "v" => Some("\u{b}"),
        "0" => Some("\0"),
        "'" => Some("'"),
        "\"" => Some("\""),
        "\\" => Some("\\"),
        _ => None,
    };
    if let Some(text) = simple {
        return Some(Unit::Text(text.into()));
    }
    let code_point = |cp: u32| {
        if (0xD800..=0xDFFF).contains(&cp) {
            Some(Unit::Surrogate(cp))
        } else {
            char::from_u32(cp).map(|c| Unit::Text(c.into()))
        }
    };
    if let Some(digits) = body.strip_prefix('x') {
        if digits.len() != 2 {
            return None;
        }
        return char::from_u32(hex(digits)?).map(|c| Unit::Text(c.into()));
    }
    if let Some(digits) = body.strip_prefix("u{").and_then(|b| b.strip_suffix('}')) {
        let cp = hex(digits)?;
        if cp > 0x10FFFF {
            return None;
        }
        return code_point(cp);
    }
    if let Some(digits) = body.strip_prefix('u') {
        if digits.len() != 4 {
            return None;
        }
        return code_point(hex(digits)?);
    }
    let mut chars = body.chars();
    let first = chars.next()?;
    if first.is_numeric() {
        return None;
    }
    chars.next().is_none().then(|| Unit::Text(body.into()))
}

/// `_ts_decode_string_literal`: the value of a string literal without
/// errors; `None` for an empty value or one that cannot be decoded.
pub fn ts_decode_string_literal(node: Node<'_>, source: &[u8]) -> Option<String> {
    if node.kind_name() != "string" || node.has_error() {
        return None;
    }
    let mut out = String::new();
    let mut pending_high: Option<u32> = None;
    for child in named(node).into_iter().filter(|c| !c.is_extra()) {
        match child.kind_name() {
            "string_fragment" => {
                let frag = read_text(child, source);
                if !frag.is_empty() {
                    if pending_high.is_some() {
                        return None;
                    }
                    out.push_str(&frag);
                }
            }
            "escape_sequence" => match decode_escape_unit(&read_text(child, source))? {
                Unit::Surrogate(unit) if (0xD800..=0xDBFF).contains(&unit) => {
                    if pending_high.is_some() {
                        return None;
                    }
                    pending_high = Some(unit);
                }
                Unit::Surrogate(unit) => {
                    let high = pending_high.take()?;
                    let cp = 0x10000 + ((high - 0xD800) << 10) + (unit - 0xDC00);
                    out.push(char::from_u32(cp)?);
                }
                Unit::Text(text) => {
                    if !text.is_empty() {
                        if pending_high.is_some() {
                            return None;
                        }
                        out.push_str(&text);
                    }
                }
            },
            _ => return None,
        }
    }
    if pending_high.is_some() || out.is_empty() {
        return None;
    }
    Some(out)
}

/// `_ts_lookup_key_name`: the string of a literal key type (`"run"`).
fn lookup_key_name(key: Node<'_>, source: &[u8]) -> Option<String> {
    let key = ts_unwrap_type(Some(key)).filter(|k| k.kind_name() == "literal_type")?;
    let inner: Vec<_> = named(key).into_iter().filter(|c| !c.is_extra()).collect();
    match inner.as_slice() {
        [s] if s.kind_name() == "string" && !s.has_error() => ts_decode_string_literal(*s, source),
        _ => None,
    }
}

/// `_ts_bind_type_arguments`: the declaration's type parameters bound to
/// the supplied arguments (read in `caller`), else to their defaults (read
/// with the parameters bound before them).
fn bind_type_arguments<'t>(
    decl: Node<'t>,
    args: Option<Node<'t>>,
    caller: &TypeEnv<'t>,
    source: &[u8],
) -> Option<TypeEnv<'t>> {
    let params_node = decl.child_by_field_name("type_parameters")?;
    let args_node = args?;
    if params_node.has_error() || args_node.has_error() {
        return None;
    }
    let params: Vec<_> = named(params_node)
        .into_iter()
        .filter(|p| p.kind_name() == "type_parameter")
        .collect();
    let args: Vec<_> = named(args_node)
        .into_iter()
        .filter(|a| !a.is_extra())
        .collect();
    if params.is_empty() || args.is_empty() || args.len() > params.len() {
        return None;
    }
    let mut bound = TypeEnv::default();
    for (i, param) in params.iter().enumerate() {
        let name = param
            .child_by_field_name("name")
            .map(|n| read_text(n, source))
            .unwrap_or_default();
        if name.is_empty() {
            return None;
        }
        if let Some(arg) = args.get(i) {
            bound.0.insert(name, (*arg, caller.clone()));
        } else {
            let default = param
                .child_by_field_name("value")
                .filter(|d| !d.has_error())?;
            let inner: Vec<_> = named(default)
                .into_iter()
                .filter(|c| !c.is_extra())
                .collect();
            let [value] = inner.as_slice() else {
                return None;
            };
            // The parameters bound so far, without this one.
            let earlier = bound.clone();
            bound.0.insert(name, (*value, earlier));
        }
    }
    Some(bound)
}

/// `_ts_lookup_member_in_target`: whether `target` declares `key`, and the
/// member's resolved type when that is unambiguous.
fn lookup_member<'t>(
    target: Node<'t>,
    key: &str,
    l: &Lookup<'_, 't>,
    seen: &BTreeSet<usize>,
    env: &TypeEnv<'t>,
) -> (bool, Option<(Node<'t>, TypeEnv<'t>)>) {
    match target.kind_name() {
        "interface_declaration" => {
            if target.has_error() || seen.len() >= 16 || seen.contains(&target.id()) {
                return (false, None);
            }
            let mut next = seen.clone();
            next.insert(target.id());
            if let Some(body) = target.child_by_field_name("body") {
                let (found, resolved) = lookup_member(body, key, l, &next, env);
                if found {
                    return (true, resolved);
                }
            }
            let mut inherited: Vec<Option<(Node<'t>, TypeEnv<'t>)>> = vec![];
            for clause in super::engine_types::children(target) {
                if clause.kind_name() != "extends_type_clause" {
                    continue;
                }
                for base in named(clause).into_iter().filter(|b| !b.is_extra()) {
                    let Some((base, base_env)) = resolve_indexed_target(Some(base), l, &next, env)
                    else {
                        continue;
                    };
                    let (found, resolved) = lookup_member(base, key, l, &next, &base_env);
                    if found {
                        inherited.push(resolved);
                    }
                }
            }
            if inherited.is_empty() {
                return (false, None);
            }
            if inherited.iter().any(Option::is_none) {
                return (true, None);
            }
            if inherited.len() == 1
                || inherited.iter().all(|r| {
                    r.as_ref().is_some_and(|(n, _)| {
                        matches!(n.kind_name(), "method_signature" | "function_type")
                    })
                })
            {
                return (true, inherited.swap_remove(0));
            }
            (true, None)
        }
        "interface_body" | "object_type" => {
            if target.has_error() {
                return (false, None);
            }
            let matches: Vec<_> = named(target)
                .into_iter()
                .filter(|m| matches!(m.kind_name(), "method_signature" | "property_signature"))
                .filter(|m| {
                    let Some(ident) = m.child_by_field_name("name") else {
                        return false;
                    };
                    let name = match ident.kind_name() {
                        "property_identifier" => Some(read_text(ident, l.source)),
                        "string" => ts_decode_string_literal(ident, l.source),
                        _ => None,
                    };
                    name.as_deref() == Some(key)
                })
                .collect();
            if matches.is_empty() {
                return (false, None);
            }
            if matches
                .iter()
                .any(|m| m.kind_name() == "property_signature")
            {
                if matches.len() != 1 {
                    return (true, None);
                }
                return (
                    true,
                    resolve_indexed_target(matches[0].child_by_field_name("type"), l, seen, env),
                );
            }
            (true, Some((matches[0], env.clone())))
        }
        _ => (false, None),
    }
}

/// A same-file declaration's object type: an interface, or the object type
/// (or further resolved value) of a type alias.
fn declared_target<'t>(
    decl: Node<'t>,
    l: &Lookup<'_, 't>,
    seen: &BTreeSet<usize>,
    env: TypeEnv<'t>,
) -> Option<(Node<'t>, TypeEnv<'t>)> {
    match decl.kind_name() {
        "interface_declaration" => Some((decl, env)),
        "type_alias_declaration" => {
            let value = decl.child_by_field_name("value");
            match value.and_then(|v| (l.object_literal_type)(v)) {
                Some(body) => Some((body, env)),
                None => resolve_indexed_target(value, l, seen, &env),
            }
        }
        _ => None,
    }
}

/// `_ts_resolve_indexed_target`: the declaration node a type names, with
/// the type environment to read it in.
fn resolve_indexed_target<'t>(
    type_node: Option<Node<'t>>,
    l: &Lookup<'_, 't>,
    seen: &BTreeSet<usize>,
    env: &TypeEnv<'t>,
) -> Option<(Node<'t>, TypeEnv<'t>)> {
    let node = ts_unwrap_type(type_node)?;
    if node.has_error() || seen.len() >= 16 || seen.contains(&node.id()) {
        return None;
    }
    let mut next = seen.clone();
    next.insert(node.id());
    if node.kind_name() == "type_identifier" {
        let name = read_text(node, l.source);
        if let Some((arg, arg_env)) = env.0.get(&name) {
            return resolve_indexed_target(Some(*arg), l, &next, arg_env);
        }
        let decl = ts_receiver_type_binding(node, &name, l.source, l.class_types)
            .filter(|d| d.child_by_field_name("type_parameters").is_none())?;
        return declared_target(decl, l, &next, TypeEnv::default());
    }
    if let Some(body) = (l.object_literal_type)(node) {
        return Some((body, env.clone()));
    }
    if node.kind_name() == "generic_type" {
        let name_node = node
            .child_by_field_name("name")
            .filter(|n| n.kind_name() == "type_identifier")?;
        let name = read_text(name_node, l.source);
        if env.0.contains_key(&name) {
            return None;
        }
        let decl = ts_receiver_type_binding(name_node, &name, l.source, l.class_types)?;
        let bound = bind_type_arguments(
            decl,
            node.child_by_field_name("type_arguments"),
            env,
            l.source,
        )?;
        return declared_target(decl, l, &next, bound);
    }
    if matches!(node.kind_name(), "interface_body" | "function_type") {
        return Some((node, env.clone()));
    }
    if node.kind_name() != "lookup_type" {
        return None;
    }
    let parts: Vec<_> = named(node).into_iter().filter(|c| !c.is_extra()).collect();
    let [object, key] = parts.as_slice() else {
        return None;
    };
    let target = resolve_indexed_target(Some(*object), l, &next, env);
    let key = lookup_key_name(*key, l.source);
    let ((target, target_env), key) = (target?, key?);
    lookup_member(target, &key, l, &next, &target_env).1
}

/// `_ts_indexed_callable_property`: a `property_signature` typed through
/// same-file indexed access to a method signature or function type.
pub fn ts_indexed_callable_property<'t>(member: Node<'t>, l: &Lookup<'_, 't>) -> bool {
    if member.kind_name() != "property_signature" {
        return false;
    }
    let Some(type_node) = ts_unwrap_type(member.child_by_field_name("type"))
        .filter(|t| t.kind_name() == "lookup_type")
    else {
        return false;
    };
    resolve_indexed_target(Some(type_node), l, &BTreeSet::new(), &TypeEnv::default())
        .is_some_and(|(n, _)| matches!(n.kind_name(), "method_signature" | "function_type"))
}
