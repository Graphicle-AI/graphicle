// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/rust.py
//! Rust source extraction with trait members and conservative impl ownership.
use super::base::{file_stem, is_language_builtin, make_id, read_text};
use crate::{fsutil, io_compat, path_syntax, regex_compat};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
    sync::LazyLock,
};
use tree_sitter::Node;
fn children(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    super::base::each_child(node)
}
fn named(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    children(node).filter(|n| n.is_named())
}
fn trim(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'))
}
const PAYLOAD_TYPES: &[&str] = &[
    "type_identifier",
    "generic_type",
    "scoped_type_identifier",
    "reference_type",
    "primitive_type",
    "tuple_type",
    "array_type",
];
pub const TRAIT_METHOD_BLOCKLIST: &[&str] = &[
    "new",
    "default",
    "parse",
    "from_str",
    "now",
    "clone",
    "into",
    "from",
    "to_string",
    "to_owned",
    "len",
    "is_empty",
    "iter",
    "next",
    "build",
    "start",
    "run",
    "init",
    "app",
    "get",
    "set",
    "push",
    "pop",
    "insert",
    "remove",
    "contains",
    "collect",
    "map",
    "filter",
    "unwrap",
    "expect",
    "ok",
    "err",
    "some",
    "none",
    "send",
    "recv",
    "lock",
    "read",
    "write",
];
/// Rust prelude / std types. Language-local rather than part of the shared
/// builtin globals: `Path`, `Result`, `Error` and friends are ordinary user
/// type names elsewhere. Without it every `Option`/`Vec`/`String` annotation
/// resolves to a few canonical nodes that become the top god nodes.
pub const RUST_BUILTIN_TYPES: &[&str] = &[
    "String",
    "str",
    "Option",
    "Result",
    "Vec",
    "VecDeque",
    "Box",
    "Rc",
    "Arc",
    "Weak",
    "RefCell",
    "Cell",
    "Cow",
    "Pin",
    "HashMap",
    "HashSet",
    "BTreeMap",
    "BTreeSet",
    "BinaryHeap",
    "Path",
    "PathBuf",
    "OsStr",
    "OsString",
    "CStr",
    "CString",
    "Duration",
    "Instant",
    "SystemTime",
    "Ordering",
    "Range",
    "RangeInclusive",
    "RangeFrom",
    "RangeTo",
    "RangeFull",
    "PhantomData",
    "ManuallyDrop",
    "NonZeroU8",
    "NonZeroU16",
    "NonZeroU32",
    "NonZeroU64",
    "NonZeroUsize",
    "Some",
    "None",
    "Ok",
    "Err",
    "Self",
    "Default",
    "Clone",
    "Copy",
    "Debug",
    "Display",
    "Error",
    "From",
    "Into",
    "TryFrom",
    "TryInto",
    "AsRef",
    "AsMut",
    "Iterator",
    "IntoIterator",
    "Extend",
    "PartialEq",
    "Eq",
    "PartialOrd",
    "Ord",
    "Hash",
    "Send",
    "Sync",
    "Sized",
    "Drop",
    "Deref",
    "DerefMut",
    "Future",
    "Fn",
    "FnMut",
    "FnOnce",
];
const RUST_PRIMITIVE_TYPES: &[&str] = &[
    "bool", "char", "str", "f32", "f64", "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16",
    "u32", "u64", "u128", "usize",
];
/// `_rust_is_trait_ref` (Graphify 0.9.113): whether ref `idx` collected from
/// a trait position is the trait itself. A prelude trait is filtered out
/// (`From<A>` leaves only `A`, a generic argument), and `Fn(A) -> R` sugar,
/// bare or under `for<'a>`, lists plain parameter and return types.
fn is_trait_ref(node: Node<'_>, idx: usize, role: &str) -> bool {
    let node = if node.kind() == "higher_ranked_trait_bound" {
        node.child_by_field_name("type").unwrap_or(node)
    } else {
        node
    };
    idx == 0 && role == "type" && node.kind() != "function_type"
}
/// `_rust_type_last_segment`: `crate::a::Foo<T>` -> `Foo`, the last path
/// segment without generic arguments; a leading `&`, `&'a mut` or `dyn` is
/// not part of it.
pub fn type_last_segment(text: &str) -> String {
    static LEAD: LazyLock<regex::Regex> =
        LazyLock::new(|| regex_compat::compile(r"^(?:&\s*(?:'\w+\s+)?(?:mut\s+)?|dyn\s+)"));
    let text = LEAD.replace(trim(text), "");
    let mut depth = 0usize;
    let kept: String = text
        .chars()
        .filter(|&ch| match ch {
            '<' => {
                depth += 1;
                false
            }
            '>' => {
                depth = depth.saturating_sub(1);
                false
            }
            _ => depth == 0,
        })
        .collect();
    kept.split("::")
        .map(trim)
        .filter(|s| !s.is_empty())
        .last()
        .unwrap_or("")
        .to_string()
}
/// `_rust_qualifier_type`: the type a `Type::f()` call is qualified by
/// (`Foo`, `crate::a::Foo`, `Foo::<T>`, `i32`; `Self` as written), or `None`
/// for a module path (`fs::read`, `self::helper`) or `<T as Trait>`.
/// `_RUST_EXPRESSION_MACROS` (Graphify 0.9.101): the standard macros whose
/// arguments are expressions; a call written inside them is a call. Other
/// macros (`quote!`, `html!`) mean something else by `name(...)`.
const EXPRESSION_MACROS: [&str; 25] = [
    "assert",
    "assert_eq",
    "assert_ne",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "dbg",
    "eprint",
    "eprintln",
    "format",
    "format_args",
    "panic",
    "print",
    "println",
    "todo",
    "unimplemented",
    "unreachable",
    "vec",
    "write",
    "writeln",
    "debug",
    "error",
    "info",
    "trace",
    "warn",
];
/// `_rust_macro_arg_calls` (Graphify 0.9.101): the bare `f(...)` calls in a
/// macro's token tree, by line: an identifier followed by a `(` token tree,
/// not after `.`, `fn`, `$` or `#`. One after `::` comes with the path before
/// it (#133).
fn macro_arg_calls(token_tree: Node<'_>, source: &[u8]) -> Vec<(String, usize, Option<String>)> {
    let mut found = vec![];
    let mut stack = vec![token_tree];
    while let Some(tree) = stack.pop() {
        let kids = children(tree).collect::<Vec<_>>();
        for (i, child) in kids.iter().enumerate() {
            if child.kind() == "token_tree" {
                stack.push(*child);
                continue;
            }
            if child.kind() != "identifier" || i + 1 >= kids.len() {
                continue;
            }
            let next = kids[i + 1];
            if next.kind() != "token_tree" || next.child(0).is_none_or(|c| c.kind() != "(") {
                continue;
            }
            if i > 0 && matches!(kids[i - 1].kind(), "." | "fn" | "$" | "#") {
                continue;
            }
            let mut path = None;
            if i > 0 && kids[i - 1].kind() == "::" {
                let mut start = i;
                while start > 1
                    && kids[start - 1].kind() == "::"
                    && matches!(
                        kids[start - 2].kind(),
                        "identifier" | "crate" | "self" | "super"
                    )
                {
                    start -= 2;
                }
                // `::f()`, and a path this reading does not follow
                // (`Vec::<u8>::f()`, `$crate::f()`).
                if start == i || (start > 0 && matches!(kids[start - 1].kind(), "::" | "$" | ".")) {
                    continue;
                }
                let end = kids[i - 1].start_byte();
                path = Some(super::base::read_text_range(
                    kids[start].start_byte(),
                    end,
                    source,
                ));
            }
            let name = read_text(*child, source);
            if !name.is_empty() {
                found.push((name, child.start_position().row + 1, path));
            }
        }
    }
    found.sort_by_key(|(_, line, _)| *line);
    found
}
/// The type a call's path names before the function (#133): `Foo` for
/// `a::Foo`, `Foo::<T>` and `<Foo>`, the trait for `<T as Trait>`. `None`
/// for a module.
pub(crate) fn path_type(qualifier: &str) -> Option<String> {
    let mut path = trim(qualifier);
    if let Some(inner) = path.strip_prefix('<') {
        let inner = inner.strip_suffix('>').unwrap_or(inner);
        path = inner.split_once(" as ").map_or(inner, |(_, of)| of);
    }
    let last = type_last_segment(path);
    last.chars()
        .next()
        .is_some_and(char::is_uppercase)
        .then_some(last)
}
/// Whether a path's first segment is a place no source of the project is in.
pub(crate) fn standard_root(head: &str) -> bool {
    matches!(head, "std" | "core" | "alloc" | "proc_macro") || RUST_PRIMITIVE_TYPES.contains(&head)
}
/// The trait behind a trait-object type (#133): `dyn Trait`, with further
/// bounds, behind references, `Box`, `Rc` or `Arc`.
#[derive(Clone, Debug, PartialEq)]
struct TraitObject {
    /// The trait's path as written, without generic arguments.
    path: String,
    /// Held by a `Box`, `Rc` or `Arc`, whose own methods come first.
    pointer: bool,
}
const POINTERS: [&str; 3] = ["Box", "Rc", "Arc"];
/// What a `Box`, `Rc` or `Arc` answers itself, not the trait object in it.
const POINTER_METHODS: [&str; 16] = [
    "as_mut",
    "as_ref",
    "borrow",
    "borrow_mut",
    "clone",
    "clone_from",
    "cmp",
    "deref",
    "deref_mut",
    "eq",
    "fmt",
    "hash",
    "into",
    "ne",
    "partial_cmp",
    "to_string",
];
fn trait_object(ty: Node<'_>, source: &[u8]) -> Option<TraitObject> {
    let mut ty = ty;
    let mut pointer = false;
    loop {
        ty = match ty.kind() {
            "reference_type" => ty.child_by_field_name("type")?,
            // `(dyn A + Send)`; a tuple of one has a comma.
            "tuple_type" if children(ty).all(|c| c.kind() != ",") => {
                named(ty).next().filter(|_| named(ty).count() == 1)?
            }
            "bounded_type" => named(ty).next()?,
            "higher_ranked_trait_bound" => ty.child_by_field_name("type")?,
            "generic_type" if !pointer => {
                let name = ty.child_by_field_name("type")?;
                let name = type_last_segment(&read_text(name, source));
                if !POINTERS.contains(&name.as_str()) {
                    return None;
                }
                pointer = true;
                named(ty.child_by_field_name("type_arguments")?).next()?
            }
            "dynamic_type" => {
                let mut of = ty.child_by_field_name("trait")?;
                if of.kind() == "higher_ranked_trait_bound" {
                    of = of.child_by_field_name("type")?;
                }
                if of.kind() == "generic_type" {
                    of = of.child_by_field_name("type")?;
                }
                return matches!(of.kind(), "type_identifier" | "scoped_type_identifier").then(
                    || TraitObject {
                        path: read_text(of, source),
                        pointer,
                    },
                );
            }
            _ => return None,
        };
    }
}
/// The names a pattern binds (and the constants it compares with).
fn pattern_names(pattern: Node<'_>, source: &[u8], out: &mut Vec<String>) {
    if matches!(pattern.kind(), "identifier" | "shorthand_field_identifier") {
        out.push(read_text(pattern, source));
    }
    for child in named(pattern) {
        pattern_names(child, source, out);
    }
}
/// `_rust_unwrap_receiver` (Graphify 0.9.133, #6243): a receiver without the
/// parentheses and references around it.
fn unwrap_receiver(mut node: Node<'_>) -> Option<Node<'_>> {
    loop {
        node = match node.kind() {
            "parenthesized_expression" => named(node).next()?,
            "reference_expression" => node.child_by_field_name("value")?,
            _ => return Some(node),
        };
    }
}
/// `_rust_return_type` (Graphify 0.9.133, #6245): the bare outer type a
/// function returns, `Self` as its impl type; `None` for a builtin
/// (`Result<Foo, E>` is not a `Foo`) or a type with no name of its own.
fn return_type(function: Node<'_>, source: &[u8], self_type: Option<&str>) -> Option<String> {
    let ty = function.child_by_field_name("return_type").filter(|t| {
        matches!(
            t.kind(),
            "type_identifier" | "scoped_type_identifier" | "generic_type" | "reference_type"
        )
    });
    let mut ret = qualifier_type(ty, source)?;
    if ret == "Self" {
        ret = type_last_segment(self_type.filter(|s| !s.is_empty())?);
    }
    (!ret.is_empty() && !RUST_BUILTIN_TYPES.contains(&ret.as_str())).then_some(ret)
}
/// The first path segment of `a::b::C<T>`, without generic arguments.
pub(crate) fn first_segment(path: &str) -> &str {
    let first = path.split("::").next().unwrap_or("");
    trim(first.split('<').next().unwrap_or(""))
}
/// A name without the `r#` of a raw identifier.
fn plain(name: &str) -> String {
    let name = trim(name);
    name.strip_prefix("r#").unwrap_or(name).to_string()
}
/// The segments of a path written in a call, and whether it starts with
/// `::`. `None` when a segment is not a name (`Vec::<u8>`, `<T as U>`).
fn path_segments(written: &str) -> Option<(Vec<String>, bool)> {
    let written = trim(written);
    let (absolute, path) = match written.strip_prefix("::") {
        Some(path) => (true, path),
        None => (false, written),
    };
    let segments = path.split("::").map(plain).collect::<Vec<_>>();
    segments
        .iter()
        .all(|s| !s.is_empty() && s.chars().all(|c| c == '_' || c.is_alphanumeric()))
        .then_some((segments, absolute))
}
/// The modules each inline module of the file declares (`mod a;` and
/// `mod a { .. }`), by its path; the empty path is the file's own module.
fn scan_modules(
    scope: Node<'_>,
    source: &[u8],
    path: &mut Vec<String>,
    out: &mut HashMap<Vec<String>, HashSet<String>>,
) {
    for item in children(scope).filter(|n| n.kind() == "mod_item") {
        let Some(name) = item.child_by_field_name("name") else {
            continue;
        };
        let name = plain(&read_text(name, source));
        out.entry(path.clone()).or_default().insert(name.clone());
        if let Some(body) = item.child_by_field_name("body") {
            path.push(name);
            scan_modules(body, source, path, out);
            path.pop();
        }
    }
}
fn qualifier_type(path: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    let last = type_last_segment(&read_text(path?, source));
    (last.chars().next().is_some_and(char::is_uppercase)
        || RUST_PRIMITIVE_TYPES.contains(&last.as_str()))
    .then_some(last)
}
/// `_rust_use_module`: the name a plain `use` imports from, the last path
/// segment of its argument as written (`a::b` -> `b`, `a::b as c` ->
/// `b as c`, `a::*` -> `a`).
/// `_rust_use_path_info` (Graphify 0.9.121, #5398): the path segments of a
/// plain item or module binding, comments and alias left out; a trailing
/// `*` is dropped. `None` when no segment is left.
pub fn use_path_info(written: &str) -> Option<Value> {
    static COMMENTS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?s)/\*.*?\*/|//[^\n]*").unwrap());
    let clean = COMMENTS.replace_all(written, |_: &regex::Captures<'_>| {
        super::base::checkpoint();
        " "
    });
    let clean = clean.trim();
    let path = clean
        .split_once(" as ")
        .map_or(clean, |(head, _)| head)
        .trim();
    if path.is_empty() {
        return None;
    }
    let absolute = path.starts_with("::");
    let mut segments = path
        .trim_start_matches(':')
        .split("::")
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    if segments.last() == Some(&"*") {
        segments.pop();
    }
    let root = *segments.first()?;
    Some(json!({"root": root, "segments": segments, "absolute": absolute, "written": clean}))
}

pub fn use_module(argument: &str) -> String {
    let clean = argument
        .split('{')
        .next()
        .unwrap_or("")
        .trim_end_matches(':')
        .trim_end_matches('*')
        .trim_end_matches(':');
    trim(clean.split("::").last().unwrap_or("")).to_string()
}
/// The name a `use` imports, as written, for the corpus rewire (#4439): the
/// id folds its case. Only for a path rooted in this crate (`crate`, `self`,
/// `super`): `serde::Serialize` or `std::fs::File` is never the corpus's own
/// `Serialize` or `File`.
pub fn use_name(written: &str, path: &str) -> Option<String> {
    use_name_in(written, path, &HashSet::new())
}
/// [`use_name`] for a `use` beside the `mod` items `scope_mods` (0.9.93,
/// #4564): a path whose first segment is one of them is this crate's too
/// (`mod item; pub use item::Invoice;`), unless it starts with `::`, which
/// always names a crate. An inline `mod` block is a scope of its own.
pub fn use_name_in(written: &str, path: &str, scope_mods: &HashSet<String>) -> Option<String> {
    use_root_in(written, path, scope_mods).0
}
/// [`use_name_in`] and the root the `use` names (Graphify 0.9.96, #4699):
/// `crate` for a path of this crate, else its first segment (`serde_json`,
/// or a workspace crate's name).
fn use_root_in(
    written: &str,
    path: &str,
    scope_mods: &HashSet<String>,
) -> (Option<String>, String) {
    let head = trim(
        path.trim_start_matches([':', ' '])
            .split("::")
            .next()
            .unwrap_or(""),
    );
    // `item as items` -> `item` (re.match(r"[A-Za-z_][A-Za-z0-9_]*", first)).
    let ident_len = head
        .char_indices()
        .take_while(|&(i, c)| c == '_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit()))
        .count();
    let ident = &head[..ident_len];
    let local_mod = !ident.is_empty()
        && scope_mods.contains(ident)
        && !path.trim_start_matches(python_space).starts_with("::");
    if matches!(head, "crate" | "self" | "super") || local_mod {
        (
            Some(trim(written.split(" as ").next().unwrap_or("")).to_string()),
            "crate".into(),
        )
    } else {
        (None, head.to_string())
    }
}
/// Python's `str.isspace`.
fn python_space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\x1c'..='\x1f')
}
/// `_rust_use_bindings`: each binding of a `use` tree as the argument of the
/// plain `use` that binds the same name, with its line: `a::{b, c as d,
/// e::{self}, f::*}` gives `a::b`, `a::c as d`, `a::e` and `a::f::*`.
pub fn use_bindings(
    node: Node<'_>,
    source: &[u8],
    prefix: &str,
    self_path: &str,
) -> Vec<(String, usize)> {
    let line = node.start_position().row + 1;
    match node.kind() {
        "use_list" => {
            return named(node)
                .flat_map(|child| use_bindings(child, source, prefix, self_path))
                .collect();
        }
        "scoped_use_list" => {
            let Some(group) = node.child_by_field_name("list") else {
                return vec![];
            };
            let lead = format!(
                "{prefix}{}",
                super::base::read_text_range(node.start_byte(), group.start_byte(), source)
            );
            let owner = node
                .child_by_field_name("path")
                .map_or(String::new(), |path| {
                    format!("{prefix}{}", read_text(path, source))
                });
            return use_bindings(group, source, &lead, &owner);
        }
        _ => {}
    }
    let (node, alias) = if node.kind() == "use_as_clause" {
        match node.child_by_field_name("path") {
            Some(path) => (
                Some(path),
                super::base::read_text_range(path.end_byte(), node.end_byte(), source),
            ),
            None => (None, String::new()),
        }
    } else {
        (Some(node), String::new())
    };
    let Some(node) = node else {
        return vec![];
    };
    if node.kind() == "self" && !self_path.is_empty() {
        // `a::{self}` binds `a`.
        return vec![(format!("{self_path}{alias}"), line)];
    }
    if matches!(
        node.kind(),
        "use_wildcard" | "identifier" | "scoped_identifier" | "crate" | "self" | "super"
    ) {
        return vec![(format!("{prefix}{}{alias}", read_text(node, source)), line)];
    }
    vec![]
}
/// A prelude name is dropped unless `local_types` holds it. Type references
/// pass the declared struct/enum/trait names (a local `struct Result<T>`
/// shadows the prelude; a `type Result<T> = ...` alias does not), as
/// upstream's `local_type_names`; the call filter uses every local type name.
fn keep_type(text: &str, local_types: &HashSet<String>) -> bool {
    !text.is_empty() && (!RUST_BUILTIN_TYPES.contains(&text) || local_types.contains(text))
}
/// A bare name in `type_params` (the generic parameters in scope, see
/// [`type_params_in_scope`]) is skipped: `R` in `fn f<R>(r: R)` is a
/// placeholder, not a type the graph can point at. A qualified path never
/// names a type parameter (Graphify 0.9.126, #5680).
pub fn collect_type_refs(
    node: Option<Node<'_>>,
    source: &[u8],
    generic: bool,
    out: &mut Vec<(String, String)>,
    local_types: &HashSet<String>,
    type_params: &HashSet<String>,
) {
    let Some(node) = node else {
        return;
    };
    match node.kind() {
        "primitive_type" => return,
        "type_identifier" | "scoped_type_identifier" => {
            let text = read_text(node, source);
            let text = if node.kind() == "scoped_type_identifier" {
                text.rsplit("::").next().unwrap_or("")
            } else {
                &text
            };
            // The keyword `Self` is declared nowhere; as a type ref it would
            // mint one corpus-wide sourceless stub (upstream PR #2963).
            let keyword = node.kind() == "type_identifier" && text == "Self";
            let param = node.kind() == "type_identifier" && type_params.contains(text);
            if keep_type(text, local_types) && !keyword && !param {
                out.push((
                    text.into(),
                    if generic { "generic_arg" } else { "type" }.into(),
                ));
            }
            return;
        }
        "generic_type" => {
            if let Some(name) = node.child_by_field_name("type").or_else(|| {
                children(node)
                    .find(|n| matches!(n.kind(), "type_identifier" | "scoped_type_identifier"))
            }) {
                let text = read_text(name, source);
                let text = text.rsplit("::").next().unwrap_or("");
                let param = name.kind() == "type_identifier" && type_params.contains(text);
                if keep_type(text, local_types) && !param {
                    out.push((
                        text.into(),
                        if generic { "generic_arg" } else { "type" }.into(),
                    ));
                }
            }
            for args in children(node).filter(|n| n.kind() == "type_arguments") {
                for arg in named(args) {
                    collect_type_refs(Some(arg), source, true, out, local_types, type_params);
                }
            }
            return;
        }
        _ => {}
    }
    if node.is_named() {
        for n in named(node) {
            collect_type_refs(Some(n), source, generic, out, local_types, type_params);
        }
    }
}
/// `_rust_type_param_name`: the name of one entry of a `type_parameters`
/// list, None for a lifetime. Newer grammars wrap every parameter in
/// `type_parameter`; older ones leave a plain `T` bare and use
/// `constrained_type_parameter` (field `left`) and `optional_type_parameter`.
fn type_param_name(param: Node<'_>, source: &[u8]) -> Option<String> {
    let name = match param.kind() {
        "type_identifier" => return Some(read_text(param, source)),
        "type_parameter" | "const_parameter" | "optional_type_parameter" => {
            param.child_by_field_name("name")?
        }
        "constrained_type_parameter" => param.child_by_field_name("left")?,
        _ => return None,
    };
    if matches!(name.kind(), "type_identifier" | "identifier") {
        Some(read_text(name, source))
    } else {
        type_param_name(name, source)
    }
}
fn item_type_params(item: Node<'_>, source: &[u8]) -> HashSet<String> {
    item.child_by_field_name("type_parameters")
        .map(|params| {
            named(params)
                .filter_map(|p| type_param_name(p, source))
                .filter(|n| !n.is_empty())
                .collect()
        })
        .unwrap_or_default()
}
/// `_rust_type_params_in_scope` (Graphify 0.9.126, #5680): the generic type
/// and const parameter names visible inside `item`: its own list and, for
/// an associated item, its enclosing `impl` or `trait`'s.
pub fn type_params_in_scope(item: Node<'_>, source: &[u8]) -> HashSet<String> {
    let mut names = item_type_params(item, source);
    if let Some(body) = item.parent().filter(|b| b.kind() == "declaration_list")
        && let Some(owner) = body
            .parent()
            .filter(|o| matches!(o.kind(), "impl_item" | "trait_item"))
    {
        names.extend(item_type_params(owner, source));
    }
    names
}
pub fn simple_generic_impl_key(node: Node<'_>, source: &[u8]) -> Option<String> {
    if node.child_by_field_name("trait").is_some() {
        return None;
    }
    let parameters = node.child_by_field_name("type_parameters")?;
    let owner_type = node.child_by_field_name("type")?;
    if owner_type.kind() != "generic_type" || named(node).any(|n| n.kind() == "where_clause") {
        return None;
    }
    let mut params = Vec::new();
    for parameter in named(parameters) {
        if parameter.kind() != "type_parameter" {
            return None;
        }
        let names: Vec<_> = named(parameter).collect();
        if names.len() != 1 || names[0].kind() != "type_identifier" {
            return None;
        }
        let name = read_text(names[0], source);
        if name.is_empty() || params.contains(&name) {
            return None;
        }
        params.push(name);
    }
    if params.is_empty() {
        return None;
    }
    let owner = owner_type.child_by_field_name("type")?;
    if owner.kind() != "type_identifier" {
        return None;
    }
    let arguments = named(owner_type).find(|n| n.kind() == "type_arguments")?;
    let mut args = Vec::new();
    for arg in named(arguments) {
        if arg.kind() != "type_identifier" {
            return None;
        }
        args.push(read_text(arg, source));
    }
    if args != params {
        return None;
    }
    let owner = read_text(owner, source);
    if owner.is_empty() {
        None
    } else {
        Some(format!("{owner}/{}", params.len()))
    }
}
struct Body<'tree> {
    id: String,
    node: Node<'tree>,
    typ: Option<String>,
    key: Option<String>,
    /// The inline module the function is written in.
    module: Vec<String>,
    /// What `Self` is there: the impl type, or the trait (#133).
    owner: Option<String>,
    type_params: HashSet<String>,
    params: Option<Node<'tree>>,
}
struct Extractor<'source, 'tree> {
    source: &'source [u8],
    path: String,
    stem: String,
    file: String,
    nodes: Vec<Value>,
    edges: Vec<Value>,
    seen: HashSet<String>,
    bodies: Vec<Body<'tree>>,
    impl_keys: HashMap<String, Option<String>>,
    /// Bare names of free functions and types: what a bare `f()` can reach.
    labels: HashMap<String, String>,
    /// Bare names of methods: what `x.f()` can reach (#4238).
    method_labels: HashMap<String, String>,
    /// (bare impl type, method name) -> the method nodes this file's `impl`
    /// blocks define, for in-file `Type::f()` / `Self::f()` / `self.f()`.
    impl_methods: HashMap<(String, String), BTreeSet<String>>,
    /// The return types a method (by bare impl type and name) and a free
    /// function (by name) declare in this file, for `Foo::new().bar()` and
    /// `make_foo().bar()` (Graphify 0.9.133, #6245).
    impl_rets: HashMap<(String, String), BTreeSet<String>>,
    fn_rets: HashMap<String, BTreeSet<String>>,
    pairs: HashSet<(String, String)>,
    raw_calls: Vec<Value>,
    /// Every name this file defines as a type (struct/enum/trait/union/alias):
    /// the builtin filter of call names.
    local_types: HashSet<String>,
    /// Types a forward reference may bind to: the only file-level item behind
    /// their (casefolded) id (#3782). Also the builtin filter of type
    /// references (upstream rebinds `local_type_names` to this set before
    /// walking), so an alias such as `type Result<T> = ...` mints no node.
    forward_types: HashSet<String>,
    /// The generic parameters in scope of the item whose type references are
    /// read (Graphify 0.9.126, #5680).
    type_params: HashSet<String>,
    /// Data definitions (labels without `()`): a call onto one constructs.
    type_ids: HashSet<String>,
    /// `macro_rules!` macros defined in this file by bare name, kept apart
    /// from `labels` so `vec!` never cross-binds with a `vec` fn (0.9.75).
    macros: HashMap<String, String>,
    /// File-level items behind each casefolded id, `(is a type, name)`, and the
    /// declared type names behind each id: the collision census of
    /// [`Extractor::file_item`] (0.9.92, #4468).
    file_items: HashMap<String, HashSet<(bool, String)>>,
    declared_types: HashMap<String, HashSet<String>>,
    /// The bare type name each `impl` block names, by its start byte.
    impl_bare: HashMap<usize, String>,
    /// The id an impl member's name folds to inside its type's member set
    /// (`make_id(file::Type, name)`) -> every spelling folding there, and the
    /// type of the impl body being walked (Graphify 0.9.115).
    impl_member_names: HashMap<String, HashSet<String>>,
    impl_pre: Option<String>,
    /// Where each imported name comes from: `crate`, or the first segment of
    /// the `use` path (Graphify 0.9.96, #4699). A sourceless stub of such a
    /// name carries it, so the corpus rewire can scope the binding.
    use_roots: HashMap<String, BTreeSet<String>>,
    /// Unique declaration ids, the file id reserved (Graphify 0.9.98, #4854).
    decl: crate::ids::DeclIdRegistry,
    /// `mod m { .. }` blocks declared in this file: a `m::f()` binds in-file
    /// only for one of them (Graphify 0.9.101).
    inline_mods: HashSet<String>,
    /// The inline module being read, the modules each one declares, and the
    /// path each `use` binds a name to, by inline module and for the whole
    /// file (#133; paths as [`Extractor::rooted`] writes them).
    module: Vec<String>,
    declared_mods: HashMap<Vec<String>, HashSet<String>>,
    use_paths: HashMap<(Vec<String>, String), BTreeSet<Vec<String>>>,
    file_use_paths: HashMap<String, BTreeSet<Vec<String>>>,
    /// The inline modules that declare each free function, by node id.
    fn_modules: HashMap<String, BTreeSet<String>>,
    /// In-file calls written inside macro arguments, added after the parsed
    /// calls so a parsed call to the same target wins (Graphify 0.9.101).
    macro_arg_edges: Vec<Value>,
    /// The trait whose body is being walked, and what `Self` is in the
    /// function whose calls are read (#133).
    trait_name: Option<String>,
    owner: Option<String>,
    /// The fields of this file's structs that hold a trait object, by struct
    /// and field name; `None` for one declared in two ways.
    object_fields: HashMap<(String, String), Option<TraitObject>>,
    /// The names in scope that hold a trait object, innermost last; `None`
    /// hides an outer one.
    objects: Vec<(String, Option<TraitObject>)>,
}
/// What a call's receiver expression says about its type (Graphify
/// 0.9.133): the type whose in-file method is called, the written path of a
/// struct literal, and the factory call of `Foo::new().bar()` (its path, ""
/// for a free function, and its name). `chained` when the receiver is itself
/// a method call, `a.b().c()` (Graphify 0.9.134, #6311): only the one return
/// type of that method, in `qualifier`, says what is called then.
#[derive(Default)]
struct ReceiverHint {
    qualifier: Option<String>,
    literal: Option<String>,
    factory: Option<(String, String)>,
    chained: bool,
}
/// `rets` when it names one type.
fn only(rets: Option<&BTreeSet<String>>) -> Option<String> {
    rets.filter(|r| r.len() == 1)
        .and_then(|r| r.first().cloned())
}
impl<'tree> Extractor<'_, 'tree> {
    /// Whether a path starting with `first` stays in this crate as far as
    /// the file's imports say.
    fn local_root(&self, first: &str) -> bool {
        self.use_roots.get(first).is_none_or(|roots| {
            roots
                .iter()
                .all(|r| matches!(r.as_str(), "crate" | "super" | "self"))
        })
    }
    /// `path`, written in the inline module being read, as seen from the
    /// file's own module: `self::..` below it, `super::..` above it, and
    /// `crate::..` or a crate's name as written.
    fn rooted(&self, path: &[String], absolute: bool) -> Vec<String> {
        let head = path[0].as_str();
        let here = matches!(head, "self" | "super")
            || self
                .declared_mods
                .get(&self.module)
                .is_some_and(|mods| mods.contains(head));
        if absolute || !here {
            return path.to_vec();
        }
        let mut inline = self.module.clone();
        let mut above = 0;
        let mut rest = path;
        while let Some((first, tail)) = rest.split_first() {
            match first.as_str() {
                "self" => {}
                "super" if inline.pop().is_some() => {}
                "super" => above += 1,
                _ => break,
            }
            rest = tail;
        }
        let mut out = if above == 0 {
            vec!["self".to_string()]
        } else {
            vec!["super".to_string(); above]
        };
        out.extend(inline);
        out.extend_from_slice(rest);
        out
    }
    /// Record the path a `use` binds a name to. A `*` binds no name here.
    fn use_path(&mut self, info: &Value) {
        let written = info["written"].as_str().unwrap_or("");
        let (path, alias) = match written.split_once(" as ") {
            Some((path, alias)) => (path, Some(plain(alias))),
            None => (written, None),
        };
        let Some((path, absolute)) = path_segments(path) else {
            return;
        };
        let Some(bound) = alias.or_else(|| path.last().cloned()) else {
            return;
        };
        let path = self.rooted(&path, absolute);
        self.use_paths
            .entry((self.module.clone(), bound.clone()))
            .or_default()
            .insert(path.clone());
        self.file_use_paths.entry(bound).or_default().insert(path);
    }
    /// The module a call's qualifier names, as [`Extractor::rooted`] writes
    /// it: through `self`, `super`, `crate` and a leading `::`, a module
    /// declared beside the caller, or the one path a `use` binds its first
    /// segment to (#133). `None` for a type or a name the file does not
    /// explain.
    fn scope_path(&self, qualifier: &str) -> Option<Vec<String>> {
        let path = self.full_path(qualifier)?;
        let (written, _) = path_segments(qualifier)?;
        let of_type = written
            .last()?
            .chars()
            .next()
            .is_some_and(char::is_uppercase);
        (!of_type).then_some(path)
    }
    /// A path with what the file says about its first segment followed, as
    /// [`Extractor::rooted`] writes it. `None` for a name nothing explains.
    fn full_path(&self, written: &str) -> Option<Vec<String>> {
        let (path, absolute) = path_segments(written)?;
        let head = path.first()?;
        let declared = self
            .declared_mods
            .get(&self.module)
            .is_some_and(|mods| mods.contains(head));
        if absolute || declared || matches!(head.as_str(), "self" | "super" | "crate") {
            return Some(self.rooted(&path, absolute));
        }
        let uses = self
            .use_paths
            .get(&(self.module.clone(), head.clone()))
            .or_else(|| self.file_use_paths.get(head))?;
        let mut full = uses.first().filter(|_| uses.len() == 1)?.clone();
        full.extend_from_slice(&path[1..]);
        Some(full)
    }
    /// What a path starts with once a `use` that binds its first segment is
    /// followed. `None` for the standard library.
    fn path_root(&self, path: &str) -> Option<String> {
        let first = first_segment(path);
        let root = match self.scope_path(path) {
            Some(path) => path[0].clone(),
            None => match self.use_roots.get(first) {
                Some(roots) => roots.iter().find(|root| !standard_root(root))?.clone(),
                None => first.to_string(),
            },
        };
        (!standard_root(&root)).then_some(root)
    }
    /// Record a call written as a path that no pass links, so that it can be
    /// counted (#133). A path into the standard library is none.
    fn unlinked(&mut self, caller: &str, callee: &str, qualifier: &str, line: usize) {
        if qualifier.is_empty() || callee.chars().next().is_some_and(char::is_uppercase) {
            return;
        }
        let Some(root) = self.path_root(qualifier) else {
            return;
        };
        let mut call = json!({"caller_nid":caller,"rust_unlinked":callee,"scope_qualifier":qualifier,"rust_scope_root":root,"source_file":self.path,"source_location":format!("L{line}")});
        if let Some(typ) = self.scope_type(qualifier) {
            call["rust_scope_type"] = json!(typ);
        }
        self.raw_calls.push(call);
    }
    /// The type a call's path names, when [`path_type`] alone does not say
    /// it: what `Self` is, and a type imported under another name. `""` for
    /// a type parameter.
    fn scope_type(&self, qualifier: &str) -> Option<String> {
        let written = path_type(qualifier)?;
        if !qualifier.contains("::") && self.type_params.contains(&written) {
            return Some(String::new());
        }
        let named = if written == "Self" {
            type_last_segment(self.owner.as_deref()?)
        } else {
            let uses = self
                .use_paths
                .get(&(self.module.clone(), written.clone()))
                .or_else(|| self.file_use_paths.get(&written))?;
            uses.first()
                .filter(|_| uses.len() == 1 && !qualifier.contains("::"))?
                .last()?
                .clone()
        };
        (named != written).then_some(named)
    }
    /// The trait object an expression is, from the types written for names
    /// and fields: `agent`, `&*agent`, `self.agent`, `agent.clone()` and
    /// `Arc::clone(&agent)` (#133).
    fn object_of(&self, value: Node<'_>) -> Option<TraitObject> {
        let value = unwrap_receiver(value)?;
        match value.kind() {
            "identifier" => {
                let name = read_text(value, self.source);
                let (_, object) = self.objects.iter().rev().find(|(n, _)| *n == name)?;
                object.clone()
            }
            "unary_expression" if value.child(0).is_some_and(|op| op.kind() == "*") => {
                self.object_of(named(value).next()?)
            }
            "field_expression" => {
                let of = unwrap_receiver(value.child_by_field_name("value")?)?;
                if of.kind() != "self" || self.object_fields.is_empty() {
                    return None;
                }
                let owner = type_last_segment(self.owner.as_deref()?);
                let field = read_text(value.child_by_field_name("field")?, self.source);
                self.object_fields.get(&(owner, field))?.clone()
            }
            "type_cast_expression" => trait_object(value.child_by_field_name("type")?, self.source),
            "call_expression" => {
                let function = value.child_by_field_name("function")?;
                let (method, of) = match function.kind() {
                    "field_expression" => (
                        function.child_by_field_name("field")?,
                        function.child_by_field_name("value")?,
                    ),
                    "scoped_identifier" => {
                        let path = function.child_by_field_name("path")?;
                        let path = type_last_segment(&read_text(path, self.source));
                        if !POINTERS.contains(&path.as_str()) {
                            return None;
                        }
                        let arguments = value.child_by_field_name("arguments")?;
                        (
                            function.child_by_field_name("name")?,
                            named(arguments).next()?,
                        )
                    }
                    _ => return None,
                };
                let held = |object: &TraitObject| object.pointer;
                match read_text(method, self.source).as_str() {
                    "clone" => self.object_of(of).filter(held),
                    "as_ref" | "as_mut" => {
                        self.object_of(of).filter(held).map(|object| TraitObject {
                            pointer: false,
                            ..object
                        })
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }
    /// Bring the names of a pattern into scope: one name of a trait-object
    /// type holds it, any other hides a name that did.
    fn bind_objects(&mut self, pattern: Node<'_>, object: Option<TraitObject>) {
        if object.is_none() && self.objects.is_empty() {
            return;
        }
        if pattern.kind() == "identifier" {
            let name = read_text(pattern, self.source);
            if object.is_some() || self.objects.iter().any(|(n, _)| *n == name) {
                self.objects.push((name, object));
            }
            return;
        }
        let mut names = vec![];
        pattern_names(pattern, self.source, &mut names);
        names.retain(|name| self.objects.iter().any(|(n, _)| n == name));
        self.objects
            .extend(names.into_iter().map(|name| (name, None)));
    }
    /// The parameters of a function or closure, with the types written.
    fn bind_parameters(&mut self, parameters: Node<'_>) {
        for parameter in named(parameters) {
            if parameter.kind() == "parameter" {
                if let Some(pattern) = parameter.child_by_field_name("pattern") {
                    let object = parameter
                        .child_by_field_name("type")
                        .and_then(|ty| trait_object(ty, self.source));
                    self.bind_objects(pattern, object);
                }
            } else {
                self.bind_objects(parameter, None);
            }
        }
    }
    /// The fields of a struct that hold a trait object.
    fn read_object_fields(&mut self, item: Node<'_>, owner: &str) {
        let Some(body) = item.child_by_field_name("body") else {
            return;
        };
        let fields = if body.kind() == "ordered_field_declaration_list" {
            named(body)
                .filter(|n| !matches!(n.kind(), "attribute_item" | "visibility_modifier"))
                .filter(|n| !n.is_extra())
                .enumerate()
                .map(|(i, ty)| (i.to_string(), Some(ty)))
                .collect::<Vec<_>>()
        } else {
            named(body)
                .filter(|n| n.kind() == "field_declaration")
                .filter_map(|n| {
                    let name = read_text(n.child_by_field_name("name")?, self.source);
                    Some((name, n.child_by_field_name("type")))
                })
                .collect()
        };
        for (field, ty) in fields {
            let object = ty.and_then(|ty| trait_object(ty, self.source));
            let key = (owner.to_string(), field);
            match self.object_fields.get_mut(&key) {
                Some(known) if *known != object => *known = None,
                Some(_) => {}
                // A struct declared twice: a field only one of them types
                // is not known either.
                None => {
                    self.object_fields.insert(key, object);
                }
            }
        }
    }
    /// The type of a receiver whose method is called in turn, from the one
    /// return type each call in the chain declares (Graphify 0.9.134, #6311).
    fn chain_type(
        &self,
        receiver: Node<'_>,
        self_type: Option<&str>,
        depth: u32,
    ) -> Option<String> {
        if depth > 16 {
            return None;
        }
        let receiver = unwrap_receiver(receiver)?;
        let text = |n: Option<Node<'_>>| n.map(|n| read_text(n, self.source)).unwrap_or_default();
        let own_type = || self_type.filter(|s| !s.is_empty()).map(str::to_string);
        // A path into another module or crate is not resolved.
        let here = |written: &str| {
            let first = first_segment(written);
            self.local_root(first) && (!written.contains("::") || first == "self")
        };
        if receiver.kind() == "self" {
            return own_type();
        }
        if receiver.kind() == "struct_expression" {
            let name = receiver.child_by_field_name("name");
            let ty = qualifier_type(name, self.source)?;
            if ty == "Self" {
                return own_type();
            }
            return here(trim(&text(name))).then_some(ty);
        }
        if receiver.kind() != "call_expression" {
            return None;
        }
        let function = receiver.child_by_field_name("function")?;
        match function.kind() {
            "scoped_identifier" => {
                let path = function.child_by_field_name("path");
                let mut written = trim(&text(path)).to_string();
                let mut ty = qualifier_type(path, self.source)?;
                if ty == "Self" {
                    ty = own_type()?;
                    written = ty.clone();
                }
                let factory = text(function.child_by_field_name("name"));
                (!written.is_empty() && here(&written))
                    .then(|| only(self.impl_rets.get(&(type_last_segment(&ty), factory))))?
            }
            "identifier" => {
                let factory = read_text(function, self.source);
                (!is_language_builtin(&factory)).then(|| only(self.fn_rets.get(&factory)))?
            }
            "field_expression" => {
                let method = read_text(function.child_by_field_name("field")?, self.source);
                let receiver = function.child_by_field_name("value")?;
                let owner = self.chain_type(receiver, self_type, depth + 1)?;
                only(self.impl_rets.get(&(type_last_segment(&owner), method)))
            }
            _ => None,
        }
    }
    /// `Foo {}.bar()`, `(&Foo {}).bar()` (Graphify 0.9.133, #6243) and
    /// `Foo::new().bar()`, `make_foo().bar()` (#6245).
    fn receiver_hint(&self, receiver: Node<'_>, self_type: Option<&str>) -> ReceiverHint {
        let mut hint = ReceiverHint::default();
        let Some(receiver) = unwrap_receiver(receiver) else {
            return hint;
        };
        let text = |n: Option<Node<'_>>| n.map(|n| read_text(n, self.source)).unwrap_or_default();
        let own_type = self_type.unwrap_or("").to_string();
        if receiver.kind() == "struct_expression" {
            let name = receiver.child_by_field_name("name");
            let written = trim(&text(name)).to_string();
            match qualifier_type(name, self.source) {
                Some(ty) if ty == "Self" => {
                    hint.qualifier = Some(own_type.clone());
                    hint.literal = Some(own_type);
                }
                Some(ty) if self.local_root(first_segment(&written)) => {
                    if !written.contains("::") || first_segment(&written) == "self" {
                        hint.qualifier = Some(ty);
                    }
                    hint.literal = Some(written);
                }
                _ => {}
            }
        } else if receiver.kind() == "call_expression"
            && let Some(function) = receiver.child_by_field_name("function")
        {
            if function.kind() == "scoped_identifier" {
                let factory = text(function.child_by_field_name("name"));
                let path = function.child_by_field_name("path");
                let mut written = trim(&text(path)).to_string();
                let mut ty = qualifier_type(path, self.source);
                if ty.as_deref() == Some("Self") {
                    ty = Some(own_type.clone());
                    written = own_type;
                }
                if !factory.is_empty()
                    && !written.is_empty()
                    && self.local_root(first_segment(&written))
                {
                    if let Some(ty) = ty.filter(|t| !t.is_empty())
                        && (!written.contains("::") || first_segment(&written) == "self")
                    {
                        hint.qualifier = only(
                            self.impl_rets
                                .get(&(type_last_segment(&ty), factory.clone())),
                        );
                    }
                    hint.factory = Some((written, factory));
                }
            } else if function.kind() == "identifier" {
                let factory = read_text(function, self.source);
                if !factory.is_empty() && !is_language_builtin(&factory) {
                    hint.qualifier = only(self.fn_rets.get(&factory));
                    hint.factory = Some((String::new(), factory));
                }
            } else if function.kind() == "field_expression" {
                hint.chained = true;
                hint.qualifier = self.chain_type(receiver, self_type, 0);
            }
        }
        hint
    }
    /// `name_use`: mark the last edge with the name as written (#4439) for a
    /// path of this crate, record where the bound name comes from, and mark
    /// a plain `pub use` of another crate's item as a re-export (Graphify
    /// 0.9.96, #4699).
    fn name_use(
        &mut self,
        written: &str,
        path: &str,
        scope_mods: &HashSet<String>,
        reexport: bool,
    ) {
        let bound = trim(written.rsplit(" as ").next().unwrap_or("")).to_string();
        let (used, root) = use_root_in(written, path, scope_mods);
        let edge = self.edges.last_mut().unwrap();
        if let Some(used) = used {
            edge["_rust_use_name"] = json!(used);
        } else if reexport && crate::extract_python::is_identifier(&bound) {
            edge["_rust_pub_use"] = json!({"label": bound, "root": root});
        }
        self.use_roots.entry(bound).or_default().insert(root);
    }
    fn node(&mut self, id: &str, label: &str, line: usize) {
        if self.seen.insert(id.into()) {
            self.nodes.push(json!({"id":id,"label":label,"file_type":"code","source_file":self.path,"source_location":format!("L{line}")}));
        }
    }
    fn edge(
        &mut self,
        source: &str,
        target: &str,
        relation: &str,
        line: usize,
        context: Option<&str>,
    ) {
        let mut e = json!({"source":source,"target":target,"relation":relation,"confidence":"EXTRACTED","source_file":self.path,"source_location":format!("L{line}"),"weight":1.0});
        if let Some(c) = context.filter(|s| !s.is_empty()) {
            e["context"] = json!(c);
        }
        self.edges.push(e);
    }
    /// `file_item_nid` (0.9.92, #4468): distinct names that fold to one id
    /// (`fn ignore` / `struct Ignore`, `fn e` / `fn E`) get distinct ids. The
    /// one declared type of such a group keeps the plain id (type positions and
    /// `impl` blocks name it); every other member is salted with a hash of its
    /// own name. Repeats of one name (`#[cfg]` twins, an `impl` of a local
    /// type) are one member and share a node.
    /// Resolved through the file's declaration registry, so an item whose id
    /// is the file's gets its own (Graphify 0.9.98, #4854).
    fn file_item(&mut self, plain: String, name: &str) -> String {
        let id = self.file_item_salted(plain, name);
        let seen = &self.seen;
        self.decl.resolve(&id, name, "type", |id| seen.contains(id))
    }
    fn file_item_salted(&self, plain: String, name: &str) -> String {
        let Some(items) = self.file_items.get(&plain) else {
            return plain;
        };
        let names = items
            .iter()
            .map(|(_, item)| item.as_str())
            .collect::<HashSet<_>>();
        if names.len() < 2 || !names.contains(name) {
            return plain;
        }
        if self
            .declared_types
            .get(&plain)
            .is_some_and(|declared| declared.len() == 1 && declared.contains(name))
        {
            return plain;
        }
        let digest = format!("{:x}", Sha1::digest(name.as_bytes()));
        make_id([plain.as_str(), &digest[..6]])
    }
    fn named(&mut self, name: &str) -> String {
        let local = self.file_item(make_id([self.stem.as_str(), name]), name);
        if self.seen.contains(&local) || self.forward_types.contains(name) {
            return local;
        }
        let id = make_id([name]);
        if self.seen.insert(id.clone()) {
            self.nodes.push(json!({"id":id,"label":name,"file_type":"code","source_file":"","source_location":"","origin_file":self.path}));
        }
        id
    }
    fn types(&self, node: Option<Node<'_>>) -> Vec<(String, String)> {
        let mut refs = vec![];
        collect_type_refs(
            node,
            self.source,
            false,
            &mut refs,
            &self.forward_types,
            &self.type_params,
        );
        refs
    }
    fn refs(&mut self, node: Option<Node<'_>>, from: &str, line: usize, context: &str) {
        for (name, role) in self.types(node) {
            let target = self.named(&name);
            if target != from {
                self.edge(
                    from,
                    &target,
                    "references",
                    line,
                    Some(if role == "generic_arg" {
                        "generic_arg"
                    } else {
                        context
                    }),
                );
            }
        }
    }
    fn signatures(&mut self, node: Node<'_>, id: &str, line: usize) {
        let outer = std::mem::replace(
            &mut self.type_params,
            type_params_in_scope(node, self.source),
        );
        if let Some(params) = node.child_by_field_name("parameters") {
            for p in children(params).filter(|n| n.kind() == "parameter") {
                self.refs(p.child_by_field_name("type"), id, line, "parameter_type");
            }
        }
        self.refs(
            node.child_by_field_name("return_type"),
            id,
            line,
            "return_type",
        );
        self.type_params = outer;
    }
    /// `impl_member_nid` (Graphify 0.9.115): a method, const or static of an
    /// impl block whose name folds to a sibling's id (`fn foo` / `fn _foo`)
    /// is salted, every colliding spelling alike.
    fn impl_member_id(&self, parent: &str, name: &str) -> String {
        let id = make_id([parent, name]);
        let Some(pre) = self.impl_pre.as_deref() else {
            return id;
        };
        match self.impl_member_names.get(&make_id([pre, name])) {
            Some(names) if names.len() >= 2 && names.contains(name) => {
                use sha1::Digest;
                let salt = format!("{:x}", sha1::Sha1::digest(name.as_bytes()));
                make_id([id.as_str(), &salt[..6]])
            }
            _ => id,
        }
    }
    fn walk(
        &mut self,
        node: Node<'tree>,
        parent: Option<&str>,
        parent_type: Option<&str>,
        parent_key: Option<&str>,
    ) {
        let line = node.start_position().row + 1;
        match node.kind() {
            "function_item" | "function_signature_item" => {
                if let Some(name) = node.child_by_field_name("name") {
                    let name = read_text(name, self.source);
                    let id = if let Some(parent) = parent.filter(|s| !s.is_empty()) {
                        let id = self.impl_member_id(parent, &name);
                        self.node(&id, &format!(".{name}()"), line);
                        self.edge(parent, &id, "method", line, None);
                        if node.kind() == "function_item"
                            && let Some(owner) = parent_type.filter(|s| !s.is_empty())
                        {
                            self.impl_methods
                                .entry((type_last_segment(owner), name.clone()))
                                .or_default()
                                .insert(id.clone());
                        }
                        id
                    } else {
                        let id =
                            self.file_item(make_id([self.stem.as_str(), name.as_str()]), &name);
                        self.node(&id, &format!("{name}()"), line);
                        self.edge(&self.file.clone(), &id, "contains", line, None);
                        self.fn_modules
                            .entry(id.clone())
                            .or_default()
                            .insert(self.module.join("::"));
                        id
                    };
                    if let Some(ret) = return_type(node, self.source, parent_type) {
                        if let Some(n) =
                            self.nodes.iter_mut().rev().find(|n| n["id"] == id.as_str())
                        {
                            n["_rust_ret"] = json!(ret);
                        }
                        if parent.is_none_or(str::is_empty) {
                            self.fn_rets.entry(name.clone()).or_default().insert(ret);
                        } else if let Some(owner) = parent_type.filter(|s| !s.is_empty()) {
                            self.impl_rets
                                .entry((type_last_segment(owner), name.clone()))
                                .or_default()
                                .insert(ret);
                        }
                    }
                    self.signatures(node, &id, line);
                    if node.kind() == "function_item"
                        && let Some(body) = node.child_by_field_name("body")
                    {
                        self.bodies.push(Body {
                            id,
                            node: body,
                            typ: parent_type.map(str::to_string),
                            key: parent_key.map(str::to_string),
                            module: self.module.clone(),
                            owner: parent_type
                                .map(str::to_string)
                                .or_else(|| self.trait_name.clone()),
                            type_params: self.type_params.clone(),
                            params: node.child_by_field_name("parameters"),
                        });
                    }
                }
                return;
            }
            "macro_definition" => {
                // `macro_rules! name { ... }`: a macro-qualified id so it never
                // collides with a same-named fn or type; `!` marks the label.
                if let Some(name) = node.child_by_field_name("name") {
                    let name = read_text(name, self.source);
                    if !name.is_empty() {
                        let id = make_id([self.stem.as_str(), "macro", name.as_str()]);
                        self.node(&id, &format!("{name}!"), line);
                        self.edge(&self.file.clone(), &id, "contains", line, None);
                        self.macros.entry(name).or_insert(id);
                    }
                }
                return;
            }
            // An associated type in an `impl` body (`type Output = Meters;`) is
            // not a file-level item: one colliding `Output` node per `impl Add`.
            "type_item"
                if node
                    .parent()
                    .and_then(|body| body.parent())
                    .is_some_and(|owner| owner.kind() == "impl_item") =>
            {
                return;
            }
            // `type` aliases and `union` items are type nodes too (0.9.95, #4581).
            "struct_item" | "enum_item" | "trait_item" | "union_item" | "type_item" => {
                self.type_params = type_params_in_scope(node, self.source);
                if let Some(name) = node.child_by_field_name("name") {
                    let name = read_text(name, self.source);
                    let id = self.file_item(make_id([self.stem.as_str(), name.as_str()]), &name);
                    self.node(&id, &name, line);
                    if let Some(declaration) = self.nodes.iter_mut().find(|n| n["id"] == id) {
                        declaration["_rust_declaration_count"] =
                            json!(declaration["_rust_declaration_count"].as_u64().unwrap_or(0) + 1);
                    }
                    self.edge(&self.file.clone(), &id, "contains", line, None);
                    if node.kind() == "trait_item" {
                        for sub in children(node)
                            .filter(|n| n.kind() == "trait_bounds")
                            .flat_map(children)
                            .filter(|n| n.is_named())
                        {
                            for (idx, (name, role)) in self.types(Some(sub)).into_iter().enumerate()
                            {
                                let target = self.named(&name);
                                if target != id {
                                    if is_trait_ref(sub, idx, &role) {
                                        self.edge(&id, &target, "inherits", line, None);
                                    } else {
                                        self.edge(
                                            &id,
                                            &target,
                                            "references",
                                            line,
                                            Some("generic_arg"),
                                        );
                                    }
                                }
                            }
                        }
                    }
                    if node.kind() == "struct_item" {
                        self.read_object_fields(node, &name);
                    }
                    if matches!(node.kind(), "struct_item" | "union_item") {
                        for field in children(node)
                            .filter(|n| n.kind() == "field_declaration_list")
                            .flat_map(children)
                            .filter(|n| n.kind() == "field_declaration")
                        {
                            let typ = field.child_by_field_name("type").or_else(|| {
                                children(field).find(|n| {
                                    matches!(
                                        n.kind(),
                                        "type_identifier"
                                            | "generic_type"
                                            | "scoped_type_identifier"
                                            | "reference_type"
                                            | "primitive_type"
                                    )
                                })
                            });
                            self.refs(typ, &id, field.start_position().row + 1, "field");
                        }
                        for list in
                            children(node).filter(|n| n.kind() == "ordered_field_declaration_list")
                        {
                            for typ in children(list).filter(|n| PAYLOAD_TYPES.contains(&n.kind()))
                            {
                                self.refs(Some(typ), &id, list.start_position().row + 1, "field");
                            }
                        }
                    }
                    if node.kind() == "enum_item" {
                        for variant in children(node)
                            .filter(|n| n.kind() == "enum_variant_list")
                            .flat_map(children)
                            .filter(|n| n.kind() == "enum_variant")
                        {
                            // Each variant is a node with a `case_of` edge back to the enum.
                            let vline = variant.start_position().row + 1;
                            if let Some(vname) =
                                children(variant).find(|n| n.kind() == "identifier")
                            {
                                let vname = read_text(vname, self.source);
                                if !vname.is_empty() {
                                    let variant_id = make_id([id.as_str(), vname.as_str()]);
                                    self.node(&variant_id, &vname, vline);
                                    self.edge(&id, &variant_id, "case_of", vline, None);
                                }
                            }
                            for n in children(variant) {
                                if n.kind() == "ordered_field_declaration_list" {
                                    for typ in
                                        children(n).filter(|n| PAYLOAD_TYPES.contains(&n.kind()))
                                    {
                                        self.refs(
                                            Some(typ),
                                            &id,
                                            variant.start_position().row + 1,
                                            "field",
                                        );
                                    }
                                } else if n.kind() == "field_declaration_list" {
                                    for field in
                                        children(n).filter(|n| n.kind() == "field_declaration")
                                    {
                                        self.refs(
                                            field.child_by_field_name("type"),
                                            &id,
                                            field.start_position().row + 1,
                                            "field",
                                        );
                                    }
                                }
                            }
                        }
                    }
                    if node.kind() == "trait_item"
                        && let Some(body) = node.child_by_field_name("body")
                    {
                        let outer = self.trait_name.replace(name);
                        for n in children(body) {
                            self.walk(n, Some(&id), None, None);
                        }
                        self.trait_name = outer;
                    }
                }
                return;
            }
            "static_item" | "const_item" => {
                self.type_params = type_params_in_scope(node, self.source);
                if let Some(name) = node.child_by_field_name("name") {
                    let name = read_text(name, self.source);
                    // `const _: () = ...;` is anonymous: an id of the stem alone
                    // would replace the file node (Graphify 0.9.77).
                    if name == "_" {
                        return;
                    }
                    let id = if let Some(parent) = parent.filter(|s| !s.is_empty()) {
                        let id = self.impl_member_id(parent, &name);
                        self.node(&id, &format!(".{name}"), line);
                        self.edge(parent, &id, "contains", line, None);
                        id
                    } else {
                        let id =
                            self.file_item(make_id([self.stem.as_str(), name.as_str()]), &name);
                        self.node(&id, &name, line);
                        self.edge(&self.file.clone(), &id, "contains", line, None);
                        id
                    };
                    self.refs(node.child_by_field_name("type"), &id, line, "field");
                }
                return;
            }
            "impl_item" => {
                self.type_params = type_params_in_scope(node, self.source);
                let mut impl_pre = None;
                let mut id = None;
                let mut typ: Option<String> = None;
                let mut key = None;
                if let Some(n) = node.child_by_field_name("type") {
                    let name = trim(&read_text(n, self.source)).to_string();
                    let bare = self
                        .impl_bare
                        .get(&node.start_byte())
                        .cloned()
                        .unwrap_or_else(|| name.clone());
                    let pre = make_id([self.stem.as_str(), name.as_str()]);
                    let nid = self.file_item(pre.clone(), &bare);
                    self.node(&nid, &name, line);
                    id = Some(nid);
                    impl_pre = Some(pre);
                    key = simple_generic_impl_key(node, self.source);
                    typ = Some(trim(name.split('<').next().unwrap_or("")).into());
                }
                if let (Some(trait_node), Some(id)) =
                    (node.child_by_field_name("trait"), id.as_ref())
                {
                    for (idx, (name, role)) in self.types(Some(trait_node)).into_iter().enumerate()
                    {
                        let target = self.named(&name);
                        if target != *id {
                            if is_trait_ref(trait_node, idx, &role) {
                                self.edge(id, &target, "implements", line, None);
                            } else {
                                self.edge(id, &target, "references", line, Some("generic_arg"));
                            }
                        }
                    }
                }
                if let Some(body) = node.child_by_field_name("body") {
                    if let Some(id) = id.as_ref().filter(|_| {
                        children(body).any(|n| {
                            matches!(n.kind(), "function_item" | "function_signature_item")
                        })
                    }) {
                        let existing = self
                            .impl_keys
                            .entry(id.clone())
                            .or_insert_with(|| key.clone());
                        if *existing != key {
                            *existing = None;
                        }
                        let stored = existing.clone();
                        if let Some(impl_node) = self.nodes.iter_mut().find(|n| n["id"] == *id) {
                            if let Some(key) = stored.filter(|s| !s.is_empty()) {
                                impl_node["_rust_impl_key"] = json!(key);
                            } else {
                                impl_node
                                    .as_object_mut()
                                    .unwrap()
                                    .shift_remove("_rust_impl_key");
                            }
                        }
                    }
                    let outer = std::mem::replace(&mut self.impl_pre, impl_pre);
                    for n in children(body) {
                        self.walk(n, id.as_deref(), typ.as_deref(), key.as_deref());
                    }
                    self.impl_pre = outer;
                }
                return;
            }
            "use_declaration" => {
                if let Some(argument) = node.child_by_field_name("argument") {
                    // The `mod` items declared beside this `use` (0.9.93, #4564).
                    let scope_mods = node
                        .parent()
                        .map(|scope| {
                            children(scope)
                                .filter(|n| n.kind() == "mod_item")
                                .filter_map(|n| n.child_by_field_name("name"))
                                .map(|n| read_text(n, self.source))
                                .collect::<HashSet<_>>()
                        })
                        .unwrap_or_default();
                    // A bare `pub use` re-exports the item from the crate its
                    // path starts with; `pub(crate)` and `pub(super)` do not
                    // leave this crate (Graphify 0.9.96, #4699).
                    let reexport = children(node)
                        .find(|c| c.kind() == "visibility_modifier")
                        .is_some_and(|v| trim(&read_text(v, self.source)) == "pub");
                    let raw_use = read_text(argument, self.source);
                    let grouped = matches!(argument.kind(), "use_list" | "scoped_use_list");
                    // A plain use is read with comments and alias left out
                    // and records its module path (Graphify 0.9.121, #5398).
                    let path_info = if grouped {
                        None
                    } else {
                        use_path_info(&raw_use)
                    };
                    let written = path_info.as_ref().map_or(raw_use.clone(), |info| {
                        info["written"].as_str().unwrap().to_owned()
                    });
                    let name = use_module(&written);
                    if !name.is_empty() {
                        self.edge(
                            &self.file.clone(),
                            &make_id([name.as_str()]),
                            "imports_from",
                            line,
                            Some("import"),
                        );
                        self.name_use(&name, &written, &scope_mods, reexport);
                        if grouped {
                            // Call evidence as before; resolution drops it later.
                            self.edges.last_mut().unwrap()["_rust_use_group"] = json!(true);
                        } else if let Some(info) = path_info {
                            self.use_path(&info);
                            self.edges.last_mut().unwrap()["_rust_use_module_path"] = info;
                        }
                    }
                    // A group imports what the plain `use` of each binding would
                    // (#4135); these edges are not call evidence.
                    if grouped {
                        for (binding, line) in use_bindings(argument, self.source, "", "") {
                            let path_info = use_path_info(&binding);
                            let written = path_info.as_ref().map_or(binding.clone(), |info| {
                                info["written"].as_str().unwrap().to_owned()
                            });
                            let name = use_module(&written);
                            if !name.is_empty() {
                                self.edge(
                                    &self.file.clone(),
                                    &make_id([name.as_str()]),
                                    "imports_from",
                                    line,
                                    Some("import"),
                                );
                                self.name_use(&name, &written, &scope_mods, reexport);
                                if let Some(info) = path_info {
                                    self.use_path(&info);
                                    self.edges.last_mut().unwrap()["_rust_use_module_path"] = info;
                                }
                                self.edges.last_mut().unwrap()["_rust_use_binding"] = json!(true);
                            }
                        }
                    }
                }
                return;
            }
            _ => {}
        }
        let module = (node.kind() == "mod_item")
            .then(|| node.child_by_field_name("name"))
            .flatten()
            .map(|name| plain(&read_text(name, self.source)));
        let entered = module.is_some();
        self.module.extend(module);
        for n in children(node) {
            self.walk(n, None, None, None);
        }
        if entered {
            self.module.pop();
        }
    }
    fn calls(
        &mut self,
        node: Node<'_>,
        caller: &str,
        self_type: Option<&str>,
        self_key: Option<&str>,
    ) {
        if node.kind() == "function_item" {
            return;
        }
        // `name!(...)` invoking a local `macro_rules!` macro. A scoped
        // `log::info!` is cross-module and stays unresolved; the token-tree
        // arguments are still walked below.
        if node.kind() == "macro_invocation"
            && let Some(m) = node
                .child_by_field_name("macro")
                .filter(|m| m.kind() == "identifier")
            && let Some(target) = self
                .macros
                .get(&read_text(m, self.source))
                .filter(|t| *t != caller)
                .cloned()
            && self.pairs.insert((caller.into(), target.clone()))
        {
            self.edge(
                caller,
                &target,
                "calls",
                node.start_position().row + 1,
                Some("call"),
            );
        }
        // A call inside an expression macro's arguments is only a token
        // pattern: bound in-file as INFERRED, or handed to the cross-file pass
        // (Graphify 0.9.101).
        if node.kind() == "macro_invocation" {
            let macro_node = node.child_by_field_name("macro");
            let invoked = match macro_node {
                Some(m) if m.kind() == "scoped_identifier" => m.child_by_field_name("name"),
                other => other,
            };
            let args = children(node).find(|c| c.kind() == "token_tree");
            if let (Some(args), Some(invoked)) = (args, invoked)
                && EXPRESSION_MACROS.contains(&read_text(invoked, self.source).as_str())
            {
                for (callee, line, path) in macro_arg_calls(args, self.source) {
                    if let Some(path) = path {
                        self.unlinked(caller, &callee, &path, line);
                        continue;
                    }
                    if callee.chars().next().is_some_and(char::is_uppercase)
                        || is_language_builtin(&callee)
                        || RUST_BUILTIN_TYPES.contains(&callee.as_str())
                        || TRAIT_METHOD_BLOCKLIST.contains(&callee.to_lowercase().as_str())
                    {
                        continue;
                    }
                    let target = self.labels.get(&callee).cloned();
                    if target.as_ref().is_some_and(|t| self.type_ids.contains(t)) {
                        continue;
                    }
                    if let Some(target) = target.filter(|t| !t.is_empty()) {
                        if target != caller {
                            self.macro_arg_edges.push(json!({"source":caller,"target":target,"relation":"calls","context":"macro_argument_call","confidence":"INFERRED","confidence_score":0.85,"source_file":self.path,"source_location":format!("L{line}"),"weight":1.0}));
                        }
                        continue;
                    }
                    self.raw_calls.push(json!({"caller_nid":caller,"callee":callee,"is_member_call":false,"source_file":self.path,"source_location":format!("L{line}")}));
                }
            }
        }
        if node.kind() == "call_expression" {
            let mut name = None;
            let mut member = false;
            let mut scoped = false;
            let mut is_self = false;
            let mut qualifier: Option<String> = None;
            let mut hint = ReceiverHint::default();
            let mut object = None;
            if let Some(function) = node.child_by_field_name("function") {
                match function.kind() {
                    "identifier" => name = Some(read_text(function, self.source)),
                    "field_expression" => {
                        member = true;
                        name = function
                            .child_by_field_name("field")
                            .map(|n| read_text(n, self.source));
                        let receiver = function.child_by_field_name("value");
                        is_self = receiver.is_some_and(|n| n.kind() == "self");
                        object = receiver
                            .filter(|_| !is_self)
                            .and_then(|receiver| self.object_of(receiver));
                        if let Some(receiver) = receiver.filter(|_| !is_self && object.is_none()) {
                            hint = self.receiver_hint(receiver, self_type);
                            qualifier = hint.qualifier.take();
                        }
                    }
                    "scoped_identifier" => {
                        scoped = true;
                        name = function
                            .child_by_field_name("name")
                            .map(|n| read_text(n, self.source));
                        qualifier =
                            qualifier_type(function.child_by_field_name("path"), self.source);
                        if qualifier.as_deref() == Some("Self") {
                            // A trait's default method has no impl type: `""`
                            // matches no method.
                            qualifier = Some(self_type.unwrap_or("").to_string());
                        }
                    }
                    _ => {}
                }
            }
            let line = node.start_position().row + 1;
            if let Some(object) = object {
                // `agent.ready()` on a `dyn Agent` calls the trait's method,
                // found once every file is read, never the method of that
                // name one `impl` of this file has (#133).
                // A trait of the standard library has no node.
                if let Some(name) = name.filter(|name| {
                    !(object.pointer && POINTER_METHODS.contains(&name.as_str()))
                        && self.path_root(&object.path).is_some()
                }) {
                    let path = self.full_path(&object.path);
                    let path = path.map_or_else(|| object.path.clone(), |path| path.join("::"));
                    self.raw_calls.push(json!({"caller_nid":caller,"callee":name,"is_member_call":true,"rust_dyn_trait":path,"source_file":self.path,"source_location":format!("L{line}")}));
                }
            } else if let Some(name) = name.as_ref().filter(|s| scoped && is_language_builtin(s)) {
                let path = node
                    .child_by_field_name("function")
                    .and_then(|f| f.child_by_field_name("path"))
                    .map(|p| read_text(p, self.source))
                    .unwrap_or_default();
                self.unlinked(caller, name, &path, line);
            } else if let Some(name) = name.filter(|s| {
                !s.is_empty()
                    && !is_language_builtin(s)
                    && (!RUST_BUILTIN_TYPES.contains(&s.as_str()) || self.local_types.contains(s))
            }) {
                let self_type = self_type.filter(|s| !s.is_empty());
                let target = if qualifier.is_some() || (is_self && self_type.is_some()) {
                    // `Type::f()`, `Self::f()` and `self.f()` name the type whose
                    // method is called: only that type's in-file method binds,
                    // not whichever `fn new` the file defines (#4238).
                    let owner = type_last_segment(
                        qualifier
                            .as_deref()
                            .filter(|q| !q.is_empty())
                            .or(self_type)
                            .unwrap_or(""),
                    );
                    let owned = self.impl_methods.get(&(owner, name.clone()));
                    let mut target = owned
                        .filter(|owned| owned.len() == 1)
                        .and_then(|owned| owned.first().cloned());
                    if target.is_none()
                        && qualifier.is_some()
                        && hint.literal.is_none()
                        && hint.factory.is_none()
                        && !hint.chained
                    {
                        // `Enum::Variant(x)` constructs a value: the variant node.
                        target = self
                            .labels
                            .get(&name)
                            .filter(|id| self.type_ids.contains(*id))
                            .cloned();
                    }
                    target
                } else if member {
                    // An untyped chained receiver binds nothing.
                    self.method_labels
                        .get(&name)
                        .filter(|_| !hint.chained)
                        .cloned()
                } else if scoped {
                    // `m::f()` names module m: in this file only for
                    // `self::f()` or an inline `mod m { .. }` declared here
                    // (Graphify 0.9.101).
                    let path = node
                        .child_by_field_name("function")
                        .and_then(|f| f.child_by_field_name("path"))
                        .map(|p| read_text(p, self.source))
                        .unwrap_or_default();
                    let head = trim(path.rsplit("::").next().unwrap_or(""));
                    // A path into another crate names no module of this file.
                    let outside = self.scope_path(&path).is_some_and(|p| names_crate(&p[0]));
                    (path == "self" || (!outside && self.inline_mods.contains(head)))
                        .then(|| self.labels.get(&name).cloned())
                        .flatten()
                } else {
                    self.labels.get(&name).cloned()
                };
                if let Some(target) = target.filter(|s| !s.is_empty() && *s != caller) {
                    if self.pairs.insert((caller.into(), target.clone())) {
                        // `Foo(x)` onto a struct/enum constructs a value.
                        let constructor = self.type_ids.contains(&target);
                        self.edge(
                            caller,
                            &target,
                            if constructor { "references" } else { "calls" },
                            node.start_position().row + 1,
                            Some(if constructor { "constructor" } else { "call" }),
                        );
                    }
                } else if scoped {
                    // A module-qualified call goes to the cross-file pass with
                    // its qualifier, unless the `use` binding its first
                    // segment names another crate (`use std::fs; fs::read()`,
                    // Graphify 0.9.101). With the module it names known, that
                    // pass binds it there, another crate of the workspace
                    // included (#133).
                    let qualifier = node
                        .child_by_field_name("function")
                        .and_then(|f| f.child_by_field_name("path"))
                        .map(|p| read_text(p, self.source))
                        .unwrap_or_default();
                    let scope_path = self.scope_path(&qualifier);
                    let wanted = match &scope_path {
                        Some(path) => !matches!(path[0].as_str(), "std" | "core" | "alloc"),
                        None => !qualifier.is_empty() && self.local_root(first_segment(&qualifier)),
                    };
                    if wanted {
                        let mut call = json!({"caller_nid":caller,"callee":name,"is_member_call":false,"is_scoped_call":true,"scope_qualifier":qualifier,"source_file":self.path,"source_location":format!("L{}",node.start_position().row+1)});
                        if let Some(path) = scope_path {
                            call["rust_scope_path"] = json!(path.join("::"));
                        }
                        if let Some(typ) = self.scope_type(&qualifier) {
                            call["rust_scope_type"] = json!(typ);
                        }
                        self.raw_calls.push(call);
                    } else {
                        self.unlinked(caller, &name, &qualifier, line);
                    }
                } else if !hint.chained
                    && (hint.factory.is_some()
                        || !TRAIT_METHOD_BLOCKLIST.contains(&name.to_lowercase().as_str()))
                {
                    // A chained factory call has its receiver's one type, so
                    // even `Foo::new().build()` is safe to leave to the
                    // corpus pass (Graphify 0.9.133, #6245).
                    let mut call = json!({"caller_nid":caller,"callee":name,"is_member_call":member,"source_file":self.path,"source_location":format!("L{}",node.start_position().row+1)});
                    if let Some(typ) = self_type.filter(|s| is_self && !s.is_empty()) {
                        call["rust_self_type"] = json!(typ);
                        if let Some(key) = self_key.filter(|s| !s.is_empty()) {
                            call["rust_self_impl_key"] = json!(key);
                        }
                    } else if let Some(literal) = hint.literal.filter(|l| !l.is_empty()) {
                        call["rust_receiver_qualifier"] = json!(literal);
                    } else if let Some((path, factory)) = hint.factory {
                        call["rust_chain_factory_callee"] = json!(factory);
                        if !path.is_empty() {
                            call["rust_chain_factory_qualifier"] = json!(path);
                        }
                    }
                    self.raw_calls.push(call);
                }
            }
        }
        // The names in scope that hold a trait object (#133).
        let scope = self.objects.len();
        if node.kind() == "closure_expression"
            && let Some(parameters) = node.child_by_field_name("parameters")
        {
            self.bind_parameters(parameters);
        }
        let pattern = matches!(
            node.kind(),
            "let_declaration" | "let_condition" | "for_expression" | "match_arm"
        )
        .then(|| node.child_by_field_name("pattern"))
        .flatten();
        for n in children(node) {
            // The body of a `for` and the value of an arm see the pattern.
            if node.kind() == "for_expression" && n.kind() == "block"
                || node.kind() == "match_arm" && n.kind() == "=>"
            {
                self.bind_objects(pattern.unwrap_or(n), None);
            }
            self.calls(n, caller, self_type, self_key);
        }
        match (node.kind(), pattern) {
            ("let_declaration", Some(pattern)) => {
                let value = node.child_by_field_name("value");
                let object = match node.child_by_field_name("type") {
                    Some(ty) => trait_object(ty, self.source),
                    None => value.and_then(|value| self.object_of(value)),
                };
                self.bind_objects(pattern, object);
            }
            ("let_condition", Some(pattern)) => self.bind_objects(pattern, None),
            (
                "block" | "closure_expression" | "for_expression" | "match_arm" | "if_expression"
                | "while_expression",
                _,
            ) => self.objects.truncate(scope),
            _ => {}
        }
    }
}
/// Whether a path's first segment names a crate, not a place in this one.
pub(crate) fn names_crate(head: &str) -> bool {
    !matches!(head, "crate" | "self" | "super")
}
fn scan_local_types(node: Node<'_>, source: &[u8], out: &mut HashSet<String>) {
    if matches!(
        node.kind(),
        "struct_item" | "enum_item" | "trait_item" | "union_item" | "type_item"
    ) && let Some(name) = node.child_by_field_name("name")
    {
        let name = read_text(name, source);
        if !name.is_empty() {
            out.insert(name);
        }
    }
    for child in children(node) {
        scan_local_types(child, source, out);
    }
}
/// Pre-scan the file-level items behind each id so a type used above its
/// declaration resolves like a use below it, but only when no other item
/// (a casefolded `fn handle`, a `const HANDLE`, an `impl` for another type)
/// shares that id (#3782).
fn scan_type_items(
    node: Node<'_>,
    source: &[u8],
    stem: &str,
    items: &mut HashMap<String, HashSet<(bool, String)>>,
    declared: &mut HashMap<String, HashSet<String>>,
    impl_bare: &mut HashMap<usize, String>,
    impl_members: &mut HashMap<String, HashSet<String>>,
) {
    let kind = node.kind();
    if matches!(
        kind,
        "struct_item"
            | "enum_item"
            | "trait_item"
            | "union_item"
            | "type_item"
            | "function_item"
            | "function_signature_item"
            | "static_item"
            | "const_item"
    ) {
        if let Some(name) = node.child_by_field_name("name") {
            let name = read_text(name, source);
            if matches!(kind, "static_item" | "const_item") && name == "_" {
                return;
            }
            let id = make_id([stem, name.as_str()]);
            let is_type = matches!(
                kind,
                "struct_item" | "enum_item" | "trait_item" | "union_item" | "type_item"
            );
            if is_type {
                declared.entry(id.clone()).or_default().insert(name.clone());
            }
            items.entry(id).or_default().insert((is_type, name));
        }
        return;
    }
    if kind == "impl_item" {
        if let Some(ty) = node.child_by_field_name("type") {
            let type_name = trim(&read_text(ty, source)).to_string();
            let mut refs = vec![];
            collect_type_refs(
                Some(ty),
                source,
                false,
                &mut refs,
                &HashSet::new(),
                &HashSet::new(),
            );
            let bare = refs
                .into_iter()
                .find(|(_, role)| role == "type")
                .map(|(name, _)| name)
                .unwrap_or_else(|| type_name.clone());
            impl_bare.insert(node.start_byte(), bare.clone());
            let pre = make_id([stem, type_name.as_str()]);
            items.entry(pre.clone()).or_default().insert((true, bare));
            // Each member grouped by the id its name folds to within the
            // type, so `foo` / `_foo` of one type collide (Graphify 0.9.115).
            for child in node
                .child_by_field_name("body")
                .into_iter()
                .flat_map(children)
            {
                if !matches!(
                    child.kind(),
                    "function_item" | "function_signature_item" | "static_item" | "const_item"
                ) {
                    continue;
                }
                let Some(member) = child.child_by_field_name("name") else {
                    continue;
                };
                let member = read_text(member, source);
                if member.is_empty() || member == "_" {
                    continue;
                }
                impl_members
                    .entry(make_id([pre.as_str(), member.as_str()]))
                    .or_default()
                    .insert(member);
            }
        }
        return;
    }
    if kind == "use_declaration" {
        return;
    }
    for child in children(node) {
        scan_type_items(
            child,
            source,
            stem,
            items,
            declared,
            impl_bare,
            impl_members,
        );
    }
}
pub fn extract_rust(path: &Path) -> Value {
    let source = match super::base::read_source_bytes(path, true) {
        Ok(s) => s,
        Err(e) => return json!({"nodes":[],"edges":[],"error":io_compat::read_error(&e,path)}),
    };
    let mut parser = tree_sitter::Parser::new();
    if let Err(e) = parser.set_language(&tree_sitter_rust::LANGUAGE.into()) {
        return json!({"nodes":[],"edges":[],"error":e.to_string()});
    }
    let Some(tree) = crate::extractors::base::parse_within_depth(&mut parser, &source) else {
        return json!({"nodes":[],"edges":[],"error":"Rust parse cancelled"});
    };
    let text = fsutil::path_string(path);
    let file = make_id([text.as_str()]);
    let parts = path_syntax::posix_parts(&text);
    let name = path_syntax::posix_name(&parts).to_string();
    let mut ex = Extractor {
        source: &source,
        path: text,
        stem: file_stem(path),
        file: file.clone(),
        nodes: vec![],
        edges: vec![],
        seen: HashSet::new(),
        bodies: vec![],
        impl_keys: HashMap::new(),
        labels: HashMap::new(),
        method_labels: HashMap::new(),
        impl_methods: HashMap::new(),
        impl_rets: HashMap::new(),
        fn_rets: HashMap::new(),
        pairs: HashSet::new(),
        raw_calls: vec![],
        local_types: HashSet::new(),
        forward_types: HashSet::new(),
        type_params: HashSet::new(),
        type_ids: HashSet::new(),
        macros: HashMap::new(),
        file_items: HashMap::new(),
        declared_types: HashMap::new(),
        impl_bare: HashMap::new(),
        impl_member_names: HashMap::new(),
        impl_pre: None,
        use_roots: HashMap::new(),
        decl: crate::ids::DeclIdRegistry::new([file.as_str()]),
        inline_mods: HashSet::new(),
        module: vec![],
        declared_mods: HashMap::new(),
        use_paths: HashMap::new(),
        file_use_paths: HashMap::new(),
        fn_modules: HashMap::new(),
        macro_arg_edges: vec![],
        trait_name: None,
        owner: None,
        object_fields: HashMap::new(),
        objects: vec![],
    };
    let mut mods = vec![tree.root_node()];
    while let Some(n) = mods.pop() {
        if n.kind() == "mod_item"
            && n.child_by_field_name("body").is_some()
            && let Some(name) = n.child_by_field_name("name")
        {
            ex.inline_mods.insert(read_text(name, &source));
        }
        mods.extend(children(n));
    }
    scan_modules(
        tree.root_node(),
        &source,
        &mut vec![],
        &mut ex.declared_mods,
    );
    scan_local_types(tree.root_node(), &source, &mut ex.local_types);
    ex.node(&file, &name, 1);
    let mut items: HashMap<String, HashSet<(bool, String)>> = HashMap::new();
    let mut declared: HashMap<String, HashSet<String>> = HashMap::new();
    let mut impl_bare = HashMap::new();
    let mut impl_members = HashMap::new();
    scan_type_items(
        tree.root_node(),
        &source,
        &ex.stem,
        &mut items,
        &mut declared,
        &mut impl_bare,
        &mut impl_members,
    );
    ex.impl_member_names = impl_members;
    // A declared type is matched by its exact name, unless a non-type item has
    // that exact name (`struct Foo {}` beside `fn Foo()`, which share a node):
    // then a forward reference keeps its sourceless stub (0.9.92, #4468).
    ex.forward_types = declared
        .iter()
        .flat_map(|(id, names)| names.iter().map(move |name| (id, name)))
        .filter(|(id, name)| {
            items[*id]
                .iter()
                .filter(|(_, item)| item == *name)
                .all(|(is_type, _)| *is_type)
        })
        .map(|(_, name)| name.clone())
        .collect();
    ex.file_items = items;
    ex.declared_types = declared;
    ex.impl_bare = impl_bare;
    ex.walk(tree.root_node(), None, None, None);
    // A bare `f()` reaches a free function or a type (a constructor), `x.f()`
    // only a method: one shared index bound `drop(x)` to `impl Drop`'s `drop`
    // and `x.len()` to a free `fn len` (#4238).
    for n in &ex.nodes {
        let (Some(label), Some(id)) = (n["label"].as_str(), n["id"].as_str()) else {
            continue;
        };
        let normalised = label.trim_matches(['(', ')']).trim_start_matches('.');
        if label.starts_with('.') {
            if label.ends_with(')') {
                ex.method_labels.insert(normalised.into(), id.into());
            }
        } else {
            ex.labels.insert(normalised.into(), id.into());
        }
    }
    ex.type_ids = ex
        .nodes
        .iter()
        .filter(|n| !n["label"].as_str().unwrap_or("").ends_with(')'))
        .filter_map(|n| n["id"].as_str().map(str::to_string))
        .collect();
    for body in std::mem::take(&mut ex.bodies) {
        ex.module = body.module;
        ex.owner = body.owner;
        ex.type_params = body.type_params;
        ex.objects.clear();
        if let Some(parameters) = body.params {
            ex.bind_parameters(parameters);
        }
        ex.calls(
            body.node,
            &body.id,
            body.typ.as_deref(),
            body.key.as_deref(),
        );
    }
    for edge in std::mem::take(&mut ex.macro_arg_edges) {
        let pair = (
            edge["source"].as_str().unwrap_or("").to_string(),
            edge["target"].as_str().unwrap_or("").to_string(),
        );
        if ex.pairs.insert(pair) {
            ex.edges.push(edge);
        }
    }
    for n in &mut ex.nodes {
        if n["source_file"].as_str().is_some_and(str::is_empty)
            && let Some(roots) = n["label"].as_str().and_then(|l| ex.use_roots.get(l))
        {
            n["_rust_use_roots"] = json!(roots);
        }
        // Only a function of an inline module carries its modules (#133).
        if let Some(modules) = n["id"].as_str().and_then(|id| ex.fn_modules.get(id))
            && modules.iter().any(|m| !m.is_empty())
        {
            n["_rust_fn_modules"] = json!(modules);
        }
    }
    ex.edges.retain(|e| {
        e["source"].as_str().is_some_and(|s| ex.seen.contains(s))
            && (e["target"].as_str().is_some_and(|s| ex.seen.contains(s))
                || matches!(e["relation"].as_str(), Some("imports" | "imports_from")))
    });
    json!({"nodes":ex.nodes,"edges":ex.edges,"raw_calls":ex.raw_calls})
}
#[cfg(test)]
mod tests {
    #[test]
    fn grammar_matches_reference() {
        let l: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
        assert_eq!(l.node_kind_count(), 355);
        assert_eq!(l.parse_state_count(), 3825);
        assert_eq!(l.abi_version(), 15);
    }

    #[test]
    fn self_return_type_does_not_mint_a_sourceless_self_node() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.rs");
        std::fs::write(
            &path,
            "struct P;\nimpl P { fn new() -> Self { P } fn scaled(&self) -> Self { P } }\n",
        )
        .unwrap();
        let result = super::extract_rust(&path);
        let nodes = result["nodes"].as_array().unwrap();
        assert!(
            nodes
                .iter()
                .all(|n| n["label"] != "Self" && n["id"] != "self"),
            "{nodes:?}"
        );
        let labels: Vec<&str> = nodes.iter().map(|n| n["label"].as_str().unwrap()).collect();
        assert_eq!(labels, ["p.rs", "P", ".new()", ".scaled()"]);
        let references = result["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["relation"] == "references")
            .count();
        assert_eq!(references, 0, "{:?}", result["edges"]);
    }
}
