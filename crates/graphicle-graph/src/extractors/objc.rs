// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/objc.py
//! Objective-C categories, protocols, selectors and receiver-type evidence.
use super::{
    base::{file_stem, make_id, read_text, ts_index},
    engine_declarator::cpp_declarator_name,
    engine_semantics::semantic_reference_edge,
    resolution_paths::resolve_c_include_path,
};
use crate::{Result, fsutil, io_compat, path_syntax};
use serde_json::{Map, Value, json};
use std::sync::LazyLock;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
};
use tree_sitter::Node;
/// An `API_AVAILABLE` platform version, `ios(13.0)`.
const ENUM_PLATFORM_VERSION: &str = r"[a-zA-Z_]\w*\s*\(\s*\d+(?:\.\d+)*\s*\)";
/// `_OBJC_ENUM_TRAILER_RE` (Graphify 0.9.131, #6114): what may sit between
/// a Foundation enum's closing brace and its semicolon. Header routing and
/// member extraction agree on it.
static ENUM_TRAILER: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    let v = ENUM_PLATFORM_VERSION;
    regex::bytes::Regex::new(&format!(
        r"(?-u)\A\}}(?:\s*(?:API_AVAILABLE\s*\(\s*{v}(?:\s*,\s*{v})*\s*\)|NS_SWIFT_NAME\s*\(\s*[a-zA-Z_]\w*(?:\.[a-zA-Z_]\w*)*\s*\)))*\s*;\z"
    ))
    .unwrap()
});
/// [`ENUM_TRAILER`] unanchored, for rewriting a trailer to `};`.
static ENUM_TRAILER_ANY: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    let v = ENUM_PLATFORM_VERSION;
    regex::bytes::Regex::new(&format!(
        r"(?-u)\}}(?:\s*(?:API_AVAILABLE\s*\(\s*{v}(?:\s*,\s*{v})*\s*\)|NS_SWIFT_NAME\s*\(\s*[a-zA-Z_]\w*(?:\.[a-zA-Z_]\w*)*\s*\)))*\s*;"
    ))
    .unwrap()
});
static ENUM_COMMENT: LazyLock<regex::bytes::Regex> =
    LazyLock::new(|| regex::bytes::Regex::new(r"(?s-u)/\*.*?(?:\*/|\z)|//[^\n]*").unwrap());
static ENUM_DIRECTIVE: LazyLock<regex::bytes::Regex> =
    LazyLock::new(|| regex::bytes::Regex::new(r"(?m-u)^[ \t]*#[^\n]*").unwrap());
static ENUM_NONNULL_WRAP: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    regex::bytes::Regex::new(
        r"(?s-u)\A\s*NS_ASSUME_NONNULL_BEGIN\b(.*)\bNS_ASSUME_NONNULL_END\s*\z",
    )
    .unwrap()
});
static ENUM_ONLY_HEADER: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    regex::bytes::Regex::new(
        r"(?-u)\A\s*(?:typedef\s+NS_(?:ENUM|OPTIONS|CLOSED_ENUM)\s*\(\s*\w+(?:\s+\w+)*\s*,\s*\w+\s*\)\s*\{[^{}]*\}\s*;\s*)+\z",
    )
    .unwrap()
});
/// `_objc_enum_text`: line endings normalised, continuations spliced and
/// comments blanked, for matching only; the parser's bytes stay intact. A
/// sample that ends inside a comment loses that suffix once (Graphify
/// 0.9.131, #6114).
pub fn enum_text(data: &[u8]) -> Vec<u8> {
    let mut text = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i] == b'\r' {
            text.push(b'\n');
            i += if data.get(i + 1) == Some(&b'\n') {
                2
            } else {
                1
            };
        } else {
            text.push(data[i]);
            i += 1;
        }
    }
    let mut spliced = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if text[i] == b'\\' && text.get(i + 1) == Some(&b'\n') {
            i += 2;
        } else {
            spliced.push(text[i]);
            i += 1;
        }
    }
    ENUM_COMMENT.replace_all(&spliced, &b" "[..]).into_owned()
}
/// `_is_foundation_enum_header` (Graphify 0.9.131, #6114): a header holding
/// only Foundation enum typedefs (`NS_ENUM`, `NS_OPTIONS`,
/// `NS_CLOSED_ENUM`) and directives. Continuations are spliced first so a
/// macro definition or a line comment cannot expose a fake typedef; a mixed
/// C header keeps its parser.
pub fn is_foundation_enum_header(head: &[u8]) -> bool {
    let text = enum_text(head);
    let text = ENUM_DIRECTIVE.replace_all(&text, &b""[..]);
    let inner = ENUM_NONNULL_WRAP
        .captures(&text)
        .map(|wrapped| wrapped[1].to_vec());
    let text = inner.unwrap_or_else(|| text.into_owned());
    let text = ENUM_TRAILER_ANY.replace_all(&text, &b"};"[..]);
    ENUM_ONLY_HEADER.is_match(&text)
}
fn children(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    (0..node.child_count()).filter_map(move |i| node.child(i))
}
fn trim(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'))
}
fn read(node: Node<'_>, source: &[u8]) -> String {
    String::from_utf8_lossy(&source[node.byte_range()]).into_owned()
}
/// Declaration markers, as the generic engine puts on every other language's
/// definitions (#2438, #3228): `_callable` is a real callable, not a
/// same-named data symbol; `_callable_class` narrows that to a type.
const CALLABLE: &[&str] = &["_callable"];
const CALLABLE_CLASS: &[&str] = &["_callable", "_callable_class"];
/// Pre-order nodes of `kind` below and at `node`.
fn descendants<'a>(node: Node<'a>, kind: &str, out: &mut Vec<Node<'a>>) {
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if n.kind() == kind {
            out.push(n);
        }
        let mut kids = children(n).collect::<Vec<_>>();
        kids.reverse();
        stack.extend(kids);
    }
}
/// Pre-order leaf tokens below `node`, comments (and their subtrees) left
/// out.
fn leaves(node: Node<'_>) -> Vec<Node<'_>> {
    let mut out = vec![];
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if n.kind() == "comment" {
            continue;
        }
        if n.child_count() == 0 {
            out.push(n);
        } else {
            let mut kids = children(n).collect::<Vec<_>>();
            kids.reverse();
            stack.extend(kids);
        }
    }
    out
}
/// An `NS_ENUM`/`NS_OPTIONS`/`NS_CLOSED_ENUM` (0.9.95, #4705) enum: `(name,
/// line, [(member, line)])`.
type MacroEnum = (String, usize, Vec<(String, usize)>);
/// `_macro_enum_members` (0.9.89, #4400, #4401): `typedef NS_ENUM(Type,
/// Name) { ... };` and `NS_OPTIONS`. The grammar does not parse these bodies
/// as enums, so a declaration is selected by its macro header's tokens (one
/// `(`, one `,`, one `)`, one underlying type, one name, after `typedef`) and
/// only its unchanged brace-delimited body is parsed alone as `enum Name
/// {...};`. Every member must map back to the same source bytes; a malformed
/// or conditional body yields no enum at all. Returns `(name, line,
/// members)`.
fn macro_enum_members(
    root: Node<'_>,
    source: &[u8],
    parser: &mut tree_sitter::Parser,
) -> Vec<MacroEnum> {
    let mut accepted = vec![];
    let mut macros = vec![];
    descendants(root, "macro_type_specifier", &mut macros);
    if macros.is_empty() {
        return accepted;
    }
    let source_leaves = leaves(root);
    'macros: for mac in macros {
        let Some(macro_name) = mac.child_by_field_name("name") else {
            continue;
        };
        if !matches!(
            read(macro_name, source).as_str(),
            "NS_ENUM" | "NS_OPTIONS" | "NS_CLOSED_ENUM"
        ) {
            continue;
        }
        // The closest preceding structural token in an enclosing node must be
        // `typedef`: no bare macro use, no text in a definition.
        let mut ancestor = mac.parent();
        while let Some(a) = ancestor {
            let preceding = leaves(a)
                .into_iter()
                .rfind(|t| t.end_byte() <= mac.start_byte());
            if preceding.is_some_and(|t| t.kind() == "typedef") {
                break;
            }
            ancestor = a.parent();
        }
        if ancestor.is_none() {
            continue;
        }
        let tokens = leaves(mac);
        let of = |kind: &str| {
            tokens
                .iter()
                .filter(|t| t.kind() == kind)
                .copied()
                .collect::<Vec<_>>()
        };
        let (opens, closes, commas) = (of("("), of(")"), of(","));
        if opens.len() != 1 || closes.len() != 1 || commas.len() != 1 {
            continue;
        }
        let (opening, closing, comma) = (opens[0], closes[0], commas[0]);
        if !(opening.end_byte() <= comma.start_byte()
            && comma.start_byte() < comma.end_byte()
            && comma.end_byte() <= closing.start_byte())
        {
            continue;
        }
        let mut descriptors = vec![];
        descendants(mac, "type_descriptor", &mut descriptors);
        let underlying = descriptors
            .into_iter()
            .filter(|n| opening.end_byte() <= n.start_byte() && n.end_byte() <= comma.start_byte())
            .collect::<Vec<_>>();
        let outer = underlying
            .iter()
            .filter(|n| {
                !underlying.iter().any(|o| {
                    o.id() != n.id()
                        && o.start_byte() <= n.start_byte()
                        && n.end_byte() <= o.end_byte()
                })
            })
            .copied()
            .collect::<Vec<_>>();
        let names = tokens
            .iter()
            .filter(|t| {
                comma.end_byte() <= t.start_byte()
                    && t.start_byte() < closing.start_byte()
                    && t.is_named()
            })
            .copied()
            .collect::<Vec<_>>();
        if outer.len() != 1
            || names.len() != 1
            || !matches!(names[0].kind(), "identifier" | "type_identifier")
        {
            continue;
        }
        // Valid headers also carry grammar ERROR wrappers: check the whole
        // argument spans rather than ignoring extra tokens in them.
        let (ty, name) = (outer[0], names[0]);
        if tokens.iter().any(|t| t.is_missing())
            || tokens.iter().any(|t| {
                (opening.end_byte() <= t.start_byte()
                    && t.start_byte() < comma.start_byte()
                    && !(ty.start_byte() <= t.start_byte() && t.end_byte() <= ty.end_byte()))
                    || (comma.end_byte() <= t.start_byte()
                        && t.start_byte() < closing.start_byte()
                        && !(name.start_byte() <= t.start_byte()
                            && t.end_byte() <= name.end_byte()))
            })
        {
            continue;
        }
        let following = source_leaves
            .iter()
            .filter(|t| t.start_byte() >= mac.end_byte())
            .copied()
            .collect::<Vec<_>>();
        let Some(&open_brace) = following.first().filter(|t| t.kind() == "{") else {
            continue;
        };
        let mut depth: i64 = 0;
        let mut close_brace = None;
        for t in &following {
            if t.kind() == "{" {
                depth += 1;
            } else if t.kind() == "}" {
                depth -= 1;
                if depth == 0 {
                    close_brace = Some(*t);
                    break;
                }
            }
            if depth < 0 {
                break;
            }
        }
        let Some(close_brace) = close_brace else {
            continue;
        };
        // Annotations may sit between the closing brace and the semicolon
        // (`} API_AVAILABLE(ios(13.0));`); between two of them the grammar
        // can insert a missing semicolon (Graphify 0.9.131, #6114).
        let Some(end) = following
            .iter()
            .find(|t| {
                t.start_byte() >= close_brace.end_byte() && t.kind() == ";" && !t.is_missing()
            })
            .map(|t| t.end_byte())
        else {
            continue;
        };
        if !ENUM_TRAILER.is_match(&enum_text(&source[close_brace.start_byte()..end])) {
            continue;
        }
        let name_bytes = &source[name.byte_range()];
        let body_bytes = &source[open_brace.start_byte()..close_brace.end_byte()];
        let mut prefix = b"enum ".to_vec();
        prefix.extend_from_slice(name_bytes);
        prefix.push(b' ');
        let mut fragment = prefix.clone();
        fragment.extend_from_slice(body_bytes);
        fragment.push(b';');
        let Some(mut tree) = crate::extractors::base::parse_or_decline(parser, &fragment) else {
            continue;
        };
        if tree.root_node().has_error() && fragment.windows(13).any(|w| w == b"__attribute__") {
            // The grammar splits `Name __attribute__((...)) = value` into an
            // enumerator, a valid attribute and an error at the assignment.
            // Mask just that attribute, keeping byte offsets and lines; the
            // whole enum then passes the same checks as a plain body
            // (Graphify 0.9.131, #6116).
            let mut masked = fragment.clone();
            let mut attrs = vec![];
            descendants(tree.root_node(), "attribute_specifier", &mut attrs);
            for attr in attrs {
                let prev = attr.prev_named_sibling();
                if attr.has_error()
                    || attr.parent().is_none_or(|p| p.kind() != "enumerator_list")
                    || prev.is_none_or(|p| {
                        p.kind() != "enumerator" || p.child_by_field_name("value").is_some()
                    })
                    || !fragment[attr.end_byte()..]
                        .trim_ascii_start()
                        .starts_with(b"=")
                {
                    continue;
                }
                for byte in &mut masked[attr.byte_range()] {
                    if !matches!(*byte, b'\r' | b'\n') {
                        *byte = b' ';
                    }
                }
            }
            if masked != fragment {
                let Some(reparsed) = crate::extractors::base::parse_or_decline(parser, &masked)
                else {
                    continue;
                };
                tree = reparsed;
            }
        }
        let fragment_root = tree.root_node();
        let mut specs = vec![];
        descendants(fragment_root, "enum_specifier", &mut specs);
        if fragment_root.has_error() || specs.len() != 1 {
            continue;
        }
        let spec = specs[0];
        let (Some(enum_name), Some(body)) = (
            spec.child_by_field_name("name"),
            spec.child_by_field_name("body"),
        ) else {
            continue;
        };
        if &fragment[enum_name.byte_range()] != name_bytes
            || spec.has_error()
            || body.kind() != "enumerator_list"
            || body.has_error()
            || body.start_byte() != prefix.len()
            || body.end_byte() != prefix.len() + body_bytes.len()
        {
            continue;
        }
        // Conditional members need preprocessor handling: no partial enum.
        if children(body).any(|c| {
            !matches!(
                c.kind(),
                "{" | "}" | "," | "comment" | "enumerator" | "attribute_specifier"
            )
        }) {
            continue;
        }
        let mut members = vec![];
        let mut previous_end: Option<usize> = None;
        for member in children(body).filter(|c| c.kind() == "enumerator") {
            // `Bad Other` parses as two clean enumerators: every later member
            // needs its separator.
            if let Some(end) = previous_end
                && !children(body).any(|t| {
                    t.kind() == "," && end <= t.start_byte() && t.start_byte() < member.start_byte()
                })
            {
                continue 'macros;
            }
            let Some(ident) = member
                .child_by_field_name("name")
                .or_else(|| children(member).find(|c| c.kind() == "identifier"))
            else {
                continue 'macros;
            };
            if member.has_error() || ident.start_byte() < body.start_byte() {
                continue 'macros;
            }
            let start = open_brace.start_byte() + ident.start_byte() - body.start_byte();
            let end = open_brace.start_byte() + ident.end_byte() - body.start_byte();
            let text = &fragment[ident.byte_range()];
            if end > close_brace.end_byte() || source.get(start..end) != Some(text) {
                continue 'macros;
            }
            let line = open_brace.start_position().row + ident.start_position().row
                - body.start_position().row
                + 1;
            members.push((String::from_utf8_lossy(text).into_owned(), line));
            previous_end = Some(member.end_byte());
        }
        accepted.push((read(name, source), mac.start_position().row + 1, members));
    }
    accepted
}
fn identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}
pub fn category_base_stem(stem: &str) -> String {
    let (head, tail) = stem
        .rsplit_once('/')
        .map(|(a, b)| (Some(a), b))
        .unwrap_or((None, stem));
    let Some((base, suffix)) = tail.split_once('+') else {
        return stem.into();
    };
    if !identifier(base) || !identifier(suffix) {
        return stem.into();
    }
    head.map(|h| format!("{h}/{base}"))
        .unwrap_or_else(|| base.into())
}
pub fn is_category(node: Node<'_>) -> bool {
    children(node).any(|n| n.kind() == "(")
}
/// `_objc_local_var_types`: `var -> ClassName` from the local declarations
/// of a method body into `table`. Returns the declaration sites of
/// capitalized locals, by node id, so such a variable shadows a class only
/// inside its own scope (Graphify 0.9.131, #6104).
pub fn local_var_types(
    body: Node<'_>,
    source: &[u8],
    table: &mut Map<String, Value>,
) -> HashMap<usize, (String, String)> {
    let mut declared = HashMap::new();
    let mut stack = vec![body];
    while let Some(node) = stack.pop() {
        if node.kind() == "method_definition" && node != body {
            continue;
        }
        if node.kind() == "declaration"
            && let Some(typ) = node
                .child_by_field_name("type")
                .or_else(|| children(node).find(|n| n.kind() == "type_identifier"))
                .filter(|n| n.kind() == "type_identifier")
        {
            let typ = trim(&read_text(typ, source)).to_string();
            let declarations: Vec<_> = children(node)
                .filter(|n| {
                    matches!(
                        n.kind(),
                        "identifier" | "pointer_declarator" | "init_declarator"
                    )
                })
                .collect();
            if typ.chars().next().is_some_and(char::is_uppercase)
                && declarations.len() == 1
                && let Some(var) =
                    cpp_declarator_name(declarations[0], source).filter(|s| !s.is_empty())
            {
                if var.chars().next().is_some_and(char::is_uppercase) {
                    declared.insert(node.id(), (var.clone(), typ.clone()));
                }
                table.entry(var).or_insert(json!(typ));
            }
        }
        stack.extend(children(node));
    }
    declared
}
fn type_identifiers(node: Node<'_>) -> Vec<Node<'_>> {
    if node.kind() == "type_identifier" {
        vec![node]
    } else {
        children(node).flat_map(type_identifiers).collect()
    }
}
#[derive(Clone)]
struct Body<'tree> {
    id: String,
    node: Node<'tree>,
    container: String,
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
    raw_calls: Vec<Value>,
    types: Map<String, Value>,
    fields: Map<String, Value>,
    /// `(container, sigil, selector parts, arity)` -> method id (#6104).
    selectors: HashMap<(String, String, Vec<String>, usize), String>,
    siblings: HashMap<String, HashSet<String>>,
    calls: HashSet<(String, String)>,
    /// A dot read of a getter and a message to it each keep their own first
    /// location (Graphify 0.9.133, #6253).
    accesses: HashSet<(String, String)>,
    /// Each container's method names by the id they fold to (Graphify
    /// 0.9.118).
    method_groups: std::collections::BTreeMap<String, BTreeSet<String>>,
}
/// `_scan_method_groups` (Graphify 0.9.118): every `@interface`,
/// `@implementation` and `@protocol`'s method names grouped by the id each
/// folds to within its container, so `-setup` / `-_setup` of one class
/// collide and those of two classes do not.
fn scan_method_groups(
    node: Node<'_>,
    source: &[u8],
    stem: &str,
    container: Option<&str>,
    out: &mut std::collections::BTreeMap<String, BTreeSet<String>>,
) {
    let first_name = || {
        children(node)
            .find(|c| c.kind() == "identifier")
            .map(|c| read(c, source))
            .filter(|s| !s.is_empty())
    };
    let own;
    let mut container = container;
    match node.kind() {
        "class_interface" | "class_implementation" => {
            if let Some(name) = first_name() {
                let base = if is_category(node) {
                    category_base_stem(stem)
                } else {
                    stem.to_string()
                };
                own = make_id([base.as_str(), name.as_str()]);
                container = Some(&own);
            }
        }
        "protocol_declaration" => {
            if let Some(name) = first_name() {
                own = make_id([stem, name.as_str()]);
                container = Some(&own);
            }
        }
        "method_declaration" | "method_definition" => {
            if let Some(container) = container {
                let name = children(node)
                    .filter(|c| c.kind() == "identifier")
                    .map(|c| read(c, source))
                    .collect::<String>();
                if !name.is_empty() {
                    out.entry(make_id([container, name.as_str()]))
                        .or_default()
                        .insert(name);
                }
            }
            return;
        }
        _ => {}
    }
    for child in children(node) {
        scan_method_groups(child, source, stem, container, out);
    }
}
impl<'tree> Extractor<'_, 'tree> {
    fn node(&mut self, id: &str, label: &str, line: usize) {
        self.marked(id, label, line, &[]);
    }
    fn marked(&mut self, id: &str, label: &str, line: usize, markers: &[&str]) {
        if self.seen.insert(id.into()) {
            let mut node = json!({"id":id,"label":label,"file_type":"code","source_file":self.path,"source_location":format!("L{line}")});
            for marker in markers {
                node[*marker] = json!(true);
            }
            self.nodes.push(node);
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
        let mut edge = json!({"source":source,"target":target,"relation":relation,"confidence":"EXTRACTED","source_file":self.path,"source_location":format!("L{line}"),"weight":1.0});
        if let Some(c) = context.filter(|s| !s.is_empty()) {
            edge["context"] = json!(c);
        }
        self.edges.push(edge);
    }
    fn named(&mut self, name: &str) -> String {
        let local = make_id([self.stem.as_str(), name]);
        if self.seen.contains(&local) {
            return local;
        }
        let id = make_id([name]);
        if self.seen.insert(id.clone()) {
            self.nodes.push(json!({"id":id,"label":name,"file_type":"code","source_file":"","source_location":"","origin_file":self.path}));
        }
        id
    }
    fn field_entry(&self, declaration: Node<'_>) -> Option<(String, String)> {
        let types: Vec<_> = children(declaration)
            .filter(|n| n.kind() == "type_identifier")
            .collect();
        let decls: Vec<_> = children(declaration)
            .filter(|n| n.kind() == "struct_declarator")
            .collect();
        if types.len() != 1 || decls.len() != 1 {
            return None;
        }
        let typ = trim(&read(types[0], self.source)).to_string();
        if !typ.chars().next().is_some_and(char::is_uppercase) {
            return None;
        }
        if decls[0].child_count() != 1 {
            return None;
        }
        let field =
            cpp_declarator_name(decls[0].child(0)?, self.source).filter(|s| !s.is_empty())?;
        Some((field, typ))
    }
    fn field(&mut self, class: &str, name: String, typ: String) {
        let table = self
            .fields
            .entry(class)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .unwrap();
        if let Some(old) = table.get_mut(&name) {
            if *old != typ {
                *old = Value::Null;
            }
        } else {
            table.insert(name, json!(typ));
        }
    }
    fn ivars(&mut self, node: Node<'_>, class: &str) {
        for decl in children(node)
            .filter(|n| n.kind() == "instance_variable")
            .flat_map(children)
            .filter(|n| n.kind() == "struct_declaration")
        {
            if let Some((name, typ)) = self.field_entry(decl) {
                self.field(class, name, typ);
            }
        }
    }
    fn reference(&mut self, source: &str, target: &str, context: &str, line: usize) -> Result<()> {
        self.edges.push(semantic_reference_edge(
            source,
            target,
            context,
            &self.path,
            &json!(line),
        )?);
        Ok(())
    }
    fn walk(&mut self, node: Node<'tree>, parent: Option<&str>) -> Result<()> {
        let line = node.start_position().row + 1;
        match node.kind() {
            "preproc_include" => {
                for n in children(node) {
                    if n.kind() == "system_lib_string" {
                        let raw = read(n, self.source);
                        let module = raw
                            .trim_matches(['<', '>'])
                            .rsplit('/')
                            .next()
                            .unwrap_or("")
                            .replace(".h", "");
                        if !module.is_empty() {
                            self.edge(
                                &self.file.clone(),
                                &make_id([module.as_str()]),
                                "imports",
                                line,
                                Some("import"),
                            );
                        }
                    } else if n.kind() == "string_literal" {
                        for sub in children(n).filter(|n| n.kind() == "string_content") {
                            let raw = read(sub, self.source);
                            let resolved = resolve_c_include_path(&raw, &self.path)
                                .map_err(crate::Error::from)?;
                            if let Some(path) = resolved {
                                self.edge(
                                    &self.file.clone(),
                                    &make_id([fsutil::path_string(&path).as_str()]),
                                    "imports",
                                    line,
                                    Some("import"),
                                );
                            } else {
                                let module = raw.rsplit('/').next().unwrap_or("").replace(".h", "");
                                if !module.is_empty() {
                                    self.edge(
                                        &self.file.clone(),
                                        &make_id([module.as_str()]),
                                        "imports",
                                        line,
                                        Some("import"),
                                    );
                                    // The quoted spelling, for the corpus pass that
                                    // resolves it to a unique header (#4354).
                                    let metadata = crate::security::sanitize_metadata(Some(
                                        &json!({"raw_include": raw, "include_kind": "quoted"}),
                                    ));
                                    if !metadata.is_empty() {
                                        self.edges.last_mut().unwrap()["metadata"] =
                                            Value::Object(metadata);
                                    }
                                }
                            }
                        }
                    }
                }
                return Ok(());
            }
            "module_import" => {
                if let Some(path) = node.child_by_field_name("path") {
                    let text = read(path, self.source);
                    let module = trim(text.split('.').next().unwrap_or(""));
                    if !module.is_empty() {
                        self.edge(
                            &self.file.clone(),
                            &make_id([module]),
                            "imports",
                            line,
                            Some("import"),
                        );
                    }
                }
                return Ok(());
            }
            "class_interface" => {
                let Some(name) = children(node).find(|n| n.kind() == "identifier") else {
                    for n in children(node) {
                        self.walk(n, parent)?;
                    }
                    return Ok(());
                };
                let name = read(name, self.source);
                let stem = if is_category(node) {
                    category_base_stem(&self.stem)
                } else {
                    self.stem.clone()
                };
                let id = make_id([stem.as_str(), name.as_str()]);
                self.marked(&id, &name, line, CALLABLE_CLASS);
                self.edge(&self.file.clone(), &id, "contains", line, None);
                let mut colon = false;
                for n in children(node) {
                    if n.kind() == ":" {
                        colon = true;
                    } else if colon && n.kind() == "identifier" {
                        let target = self.named(&read(n, self.source));
                        self.edge(&id, &target, "inherits", line, None);
                        colon = false;
                    } else if n.kind() == "parameterized_arguments" {
                        for typ in children(n)
                            .filter(|n| n.kind() == "type_name")
                            .flat_map(children)
                            .filter(|n| n.kind() == "type_identifier")
                        {
                            let target = self.named(&read(typ, self.source));
                            self.edge(&id, &target, "implements", line, None);
                        }
                    } else if n.kind() == "property_declaration" {
                        let line = n.start_position().row + 1;
                        for decl in children(n).filter(|n| n.kind() == "struct_declaration") {
                            let mut seen_types = HashSet::new();
                            for typ in children(decl)
                                .filter(|n| !matches!(n.kind(), "struct_declarator" | ";"))
                                .flat_map(type_identifiers)
                            {
                                let typ = read(typ, self.source);
                                if seen_types.insert(typ.clone()) {
                                    let target = self.named(&typ);
                                    self.reference(&id, &target, "field", line)?;
                                }
                            }
                            if let Some((name, typ)) = self.field_entry(decl) {
                                self.field(&id, name, typ);
                            }
                        }
                    } else if n.kind() == "instance_variables" {
                        self.ivars(n, &id);
                    } else if n.kind() == "method_declaration" {
                        self.walk(n, Some(&id))?;
                    }
                }
                return Ok(());
            }
            "class_implementation" => {
                let Some(name) = children(node)
                    .find(|n| n.kind() == "identifier")
                    .map(|n| read(n, self.source))
                    .filter(|s| !s.is_empty())
                else {
                    for n in children(node) {
                        self.walk(n, parent)?;
                    }
                    return Ok(());
                };
                let stem = if is_category(node) {
                    category_base_stem(&self.stem)
                } else {
                    self.stem.clone()
                };
                let id = make_id([stem.as_str(), name.as_str()]);
                if !self.seen.contains(&id) {
                    self.marked(&id, &name, line, CALLABLE_CLASS);
                    self.edge(&self.file.clone(), &id, "contains", line, None);
                }
                for n in children(node) {
                    if n.kind() == "instance_variables" {
                        self.ivars(n, &id);
                    } else if n.kind() == "implementation_definition" {
                        for sub in children(n) {
                            self.walk(sub, Some(&id))?;
                        }
                    }
                }
                return Ok(());
            }
            "protocol_declaration" => {
                if let Some(name) = children(node)
                    .find(|n| n.kind() == "identifier")
                    .map(|n| read(n, self.source))
                    .filter(|s| !s.is_empty())
                {
                    let id = make_id([self.stem.as_str(), name.as_str()]);
                    // A protocol is a type declaration like any interface.
                    self.marked(&id, &format!("<{name}>"), line, CALLABLE_CLASS);
                    self.edge(&self.file.clone(), &id, "contains", line, None);
                    for base in children(node)
                        .filter(|n| n.kind() == "protocol_reference_list")
                        .flat_map(children)
                        .filter(|n| n.kind() == "identifier")
                    {
                        let target = self.named(&read(base, self.source));
                        if target != id {
                            self.edge(&id, &target, "implements", line, None);
                        }
                    }
                    for n in children(node) {
                        self.walk(n, Some(&id))?;
                    }
                }
                return Ok(());
            }
            "method_declaration" | "method_definition" => {
                let container = parent
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&self.file)
                    .to_string();
                let prefix = children(node)
                    .find(|n| matches!(n.kind(), "+" | "-"))
                    .map(|n| n.kind())
                    .unwrap_or("-");
                let parts = children(node)
                    .filter(|n| n.kind() == "identifier")
                    .map(|n| read(n, self.source))
                    .collect::<Vec<_>>();
                let name = parts.concat();
                if !name.is_empty() {
                    // `-setup` / `-_setup` of one container are two methods
                    // (Graphify 0.9.118).
                    let id = super::engine_types::underscore_salted_nid(
                        &make_id([container.as_str(), name.as_str()]),
                        &name,
                        &self.method_groups,
                        &['_'],
                    );
                    self.marked(&id, &format!("{prefix}{name}"), line, CALLABLE);
                    let arity = children(node)
                        .filter(|n| n.kind() == "method_parameter")
                        .count();
                    self.selectors
                        .insert((container.clone(), prefix.into(), parts, arity), id.clone());
                    self.edge(&container, &id, "method", line, None);
                    if node.kind() == "method_definition" {
                        self.bodies.push(Body {
                            id,
                            node,
                            container,
                        });
                    }
                }
                return Ok(());
            }
            "type_definition" => {
                // `typedef enum [Tag] { ... } Name;` is referenced through its
                // alias (the trailing type_identifier), else the tag. NS_ENUM /
                // NS_OPTIONS go through `macro_enum_members`.
                if let Some(spec) = children(node).find(|c| c.kind() == "enum_specifier")
                    && children(spec).any(|c| c.kind() == "enumerator_list")
                    && let Some(alias) = children(node)
                        .filter(|c| c.kind() == "type_identifier")
                        .last()
                        .or_else(|| children(spec).find(|c| c.kind() == "type_identifier"))
                        .map(|c| read(c, self.source))
                        .filter(|s| !s.is_empty())
                {
                    self.emit_enum(spec, &alias, line);
                    return Ok(());
                }
            }
            "enum_specifier" => {
                // A named `enum Color { ... };` definition; forward declarations
                // and anonymous enums are not nameable definitions.
                if let Some(name) = children(node)
                    .find(|c| c.kind() == "type_identifier")
                    .map(|c| read(c, self.source))
                    .filter(|s| !s.is_empty())
                    && children(node).any(|c| c.kind() == "enumerator_list")
                {
                    self.emit_enum(node, &name, line);
                }
                return Ok(());
            }
            _ => {}
        }
        for n in children(node) {
            self.walk(n, parent)?;
        }
        Ok(())
    }
    /// A C-style enum: a type node plus one `case_of` member per enumerator
    /// (0.9.77, mirroring the other languages' enum model).
    fn emit_enum(&mut self, spec: Node<'_>, name: &str, line: usize) {
        let Some(body) = children(spec).find(|c| c.kind() == "enumerator_list") else {
            self.emit_enum_members(name, line, &[]);
            return;
        };
        let members = children(body)
            .filter(|c| c.kind() == "enumerator")
            .filter_map(|member| {
                children(member)
                    .find(|c| c.kind() == "identifier")
                    .map(|c| read(c, self.source))
                    .filter(|s| !s.is_empty())
                    .map(|name| (name, member.start_position().row + 1))
            })
            .collect::<Vec<_>>();
        self.emit_enum_members(name, line, &members);
    }
    /// The enum type node, then its members as `(name, line)`.
    fn emit_enum_members(&mut self, name: &str, line: usize, members: &[(String, usize)]) {
        let id = make_id([self.stem.as_str(), name]);
        self.node(&id, name, line);
        let file = self.file.clone();
        self.edge(&file, &id, "contains", line, None);
        for (member_name, member_line) in members {
            let member_id = make_id([id.as_str(), member_name.as_str()]);
            self.node(&member_id, member_name, *member_line);
            self.edge(&id, &member_id, "case_of", *member_line, None);
        }
    }
    fn call_edge(&mut self, caller: &str, target: &str, line: usize, access: bool) {
        let seen = if access {
            &mut self.accesses
        } else {
            &mut self.calls
        };
        if caller != target && seen.insert((caller.into(), target.into())) {
            self.edge(
                caller,
                target,
                if access { "accesses" } else { "calls" },
                line,
                if access { None } else { Some("call") },
            );
        }
    }
    fn raw_call(
        &mut self,
        caller: &str,
        callee: &str,
        receiver: &str,
        line: usize,
        self_field: bool,
    ) {
        let mut call = json!({"caller_nid":caller,"callee":callee,"is_member_call":true,"source_file":self.path,"source_location":format!("L{line}"),"receiver":receiver,"lang":"objc"});
        if self_field {
            call["receiver_kind"] = json!("self_field");
        }
        self.raw_calls.push(call);
    }
    fn walk_calls(
        &mut self,
        node: Node<'_>,
        body: &BodyScope<'_>,
        locals: &mut HashMap<String, String>,
        dots: &mut HashMap<String, &'static str>,
    ) -> Result<()> {
        let (caller, container) = (body.caller, body.container);
        // Which getters a name before a dot reads: the class's own instance
        // ones (`-`), its class ones (`+`) or none (`""`), by lexical scope:
        // the file-wide type table can hold a same-named local of another
        // method (Graphify 0.9.133, #6252).
        let mut inner_dots;
        let dots = if matches!(
            node.kind(),
            "compound_statement" | "for_statement" | "block_literal"
        ) {
            inner_dots = dots.clone();
            &mut inner_dots
        } else {
            dots
        };
        self.declare_dot_receivers(node, body.class_name, dots);
        // A block or a `for` opens a scope; a capitalized local declared in
        // it shadows a class of that name until the scope ends (#6104).
        let mut scoped;
        let locals = if !body.declared.is_empty()
            && matches!(node.kind(), "compound_statement" | "for_statement")
        {
            scoped = locals.clone();
            &mut scoped
        } else {
            locals
        };
        if let Some((var, typ)) = body.declared.get(&node.id()) {
            locals.insert(var.clone(), typ.clone());
        }
        let line = node.start_position().row + 1;
        match node.kind() {
            "message_expression" => {
                let method = node.child_by_field_name("method");
                let receiver = node.child_by_field_name("receiver");
                let recv_name = receiver
                    .filter(|n| n.kind() == "identifier")
                    .map(|n| read(n, self.source))
                    .unwrap_or_default();
                let local_type = locals.get(&recv_name).cloned();
                if !recv_name.is_empty()
                    && local_type.is_none()
                    && method.is_some_and(|n| {
                        n.kind() == "identifier" && read(n, self.source) == "alloc"
                    })
                {
                    let target = self.named(&recv_name);
                    if target != caller {
                        self.reference(caller, &target, "type", line)?;
                    }
                }
                let sel_parts = (0..node.child_count())
                    .filter_map(|i| {
                        node.child(i).filter(|n| {
                            ts_index(i).and_then(|i| node.field_name_for_child(i)) == Some("method")
                                && n.kind() == "identifier"
                        })
                    })
                    .map(|n| read(n, self.source))
                    .collect::<Vec<_>>();
                let name = sel_parts.concat();
                if !name.is_empty() {
                    // Match the written selector on a known receiver (#6104):
                    // an id suffix such as `init` also matched unrelated
                    // methods like `tabInit`.
                    let mut owner: Option<String> = None;
                    let mut kind = "-";
                    if !recv_name.is_empty() {
                        if recv_name == "self" {
                            owner = Some(container.to_string());
                            kind = body.kind;
                        } else if recv_name == "super" {
                            owner = body.bases.get(container).cloned();
                            kind = body.kind;
                        } else if let Some(local) = &local_type {
                            owner = body.classes.get(local).cloned();
                        } else if let Some(class) = body.classes.get(&recv_name) {
                            owner = Some(class.clone());
                            kind = "+";
                        }
                    } else if let Some(recv) = receiver.filter(|n| n.kind() == "message_expression")
                        && let Some(inner) = recv
                            .child_by_field_name("receiver")
                            .filter(|n| n.kind() == "identifier")
                        && !locals.contains_key(&read(inner, self.source))
                        && recv
                            .child_by_field_name("method")
                            .is_some_and(|n| read(n, self.source) == "alloc")
                    {
                        owner = body.classes.get(&read(inner, self.source)).cloned();
                    }
                    let arity = children(node).filter(|n| n.kind() == ":").count();
                    let local_name = owner
                        .as_ref()
                        .is_some_and(|o| body.names.contains(&(o.clone(), name.clone())));
                    let mut candidate = None;
                    let mut visited = HashSet::new();
                    while let Some(current) = owner.take() {
                        if !visited.insert(current.clone()) {
                            break;
                        }
                        candidate = self
                            .selectors
                            .get(&(current.clone(), kind.into(), sel_parts.clone(), arity))
                            .cloned();
                        if candidate.is_some() {
                            break;
                        }
                        owner = body.bases.get(&current).cloned();
                    }
                    if let Some(candidate) = &candidate {
                        self.call_edge(caller, candidate, line, false);
                    }
                    if let Some(receiver) = receiver {
                        if !recv_name.is_empty() && !local_name && candidate.is_none() {
                            self.raw_call(caller, &name, &recv_name, line, false);
                            if let Some(local) = &local_type {
                                self.raw_calls.last_mut().unwrap()["objc_local_type"] =
                                    json!(local);
                            }
                        } else if receiver.kind() == "field_expression" {
                            let kids: Vec<_> = children(receiver).collect();
                            if kids.len() == 3
                                && kids[0].kind() == "identifier"
                                && read(kids[0], self.source) == "self"
                                && kids[1].kind() == "."
                                && kids[2].kind() == "field_identifier"
                            {
                                self.raw_call(
                                    caller,
                                    &name,
                                    &read(kids[2], self.source),
                                    line,
                                    true,
                                );
                            }
                        }
                    }
                }
            }
            "field_expression" => {
                // Only the immediate receiver of a dot can prove the owner;
                // the walk still descends, so `self.child.name` keeps
                // `self.child` (Graphify 0.9.133, #6252).
                let mut receiver = node.child_by_field_name("argument");
                while let Some(r) = receiver.filter(|r| {
                    r.kind() == "parenthesized_expression" && r.named_child_count() == 1
                }) {
                    receiver = r.named_child(0);
                }
                let text = |field: &str| {
                    node.child_by_field_name(field)
                        .map(|n| read(n, self.source))
                        .unwrap_or_default()
                };
                let name = text("field");
                if let Some(receiver) = receiver.filter(|r| r.kind() == "identifier")
                    && text("operator") == "."
                    && !name.is_empty()
                    && let Some(sigil) = dots
                        .get(&read(receiver, self.source))
                        .filter(|sigil| !sigil.is_empty())
                    && let Some(target) = self
                        .selectors
                        .get(&(container.to_string(), sigil.to_string(), vec![name], 0))
                        .filter(|target| {
                            self.siblings
                                .get(container)
                                .is_some_and(|s| s.contains(*target))
                        })
                        .cloned()
                {
                    self.call_edge(caller, &target, line, true);
                }
            }
            "selector_expression" => {
                let name = children(node)
                    .filter(|n| n.kind() == "identifier")
                    .map(|n| read(n, self.source))
                    .collect::<String>();
                if !name.is_empty() {
                    let matches: BTreeSet<_> = self
                        .bodies
                        .iter()
                        .filter(|b| {
                            b.id == make_id([b.container.as_str(), name.as_str()]) && b.id != caller
                        })
                        .map(|b| b.id.clone())
                        .collect();
                    if matches.len() == 1 {
                        self.call_edge(caller, matches.first().unwrap(), line, false);
                    }
                }
            }
            _ => {}
        }
        for n in children(node) {
            self.walk_calls(n, body, locals, dots)?;
        }
        Ok(())
    }
    /// What `node` declares for the dots after it: a parameter or local that
    /// is one pointer to the class itself reads its instance getters, any
    /// other hides the name (Graphify 0.9.133, #6252).
    fn declare_dot_receivers(
        &self,
        node: Node<'_>,
        class_name: Option<&str>,
        dots: &mut HashMap<String, &'static str>,
    ) {
        match node.kind() {
            "method_parameter" => {
                let name = children(node).find(|c| c.kind() == "identifier");
                let declared = children(node).find(|c| c.kind() == "method_type");
                if let (Some(name), Some(declared), Some(class)) = (name, declared, class_name) {
                    let own = self.is_instance_pointer(declared, class);
                    dots.insert(read(name, self.source), if own { "-" } else { "" });
                }
            }
            kind @ ("declaration" | "parameter_declaration" | "for_statement") => {
                let ty = node.child_by_field_name("type");
                // Fast enumeration puts the declarator directly on the `for`.
                let declarators: Vec<_> = if kind == "for_statement" && ty.is_some() {
                    children(node)
                        .find(|c| matches!(c.kind(), "identifier" | "pointer_declarator"))
                        .into_iter()
                        .collect()
                } else {
                    let mut cursor = node.walk();
                    node.children_by_field_name("declarator", &mut cursor)
                        .collect()
                };
                let same_class = class_name
                    .is_some_and(|class| ty.is_some_and(|ty| read(ty, self.source) == class));
                for declarator in declarators {
                    let declarator = if declarator.kind() == "init_declarator" {
                        declarator.child_by_field_name("declarator")
                    } else {
                        Some(declarator)
                    };
                    let Some(declarator) = declarator else {
                        continue;
                    };
                    if let Some(name) =
                        cpp_declarator_name(declarator, self.source).filter(|s| !s.is_empty())
                    {
                        let pointer = declarator.kind() == "pointer_declarator"
                            && declarator
                                .child_by_field_name("declarator")
                                .is_some_and(|inner| inner.kind() == "identifier");
                        dots.insert(name, if pointer && same_class { "-" } else { "" });
                    }
                }
            }
            _ => {}
        }
    }
    /// `_is_instance_pointer`: whether a method parameter's type is one
    /// pointer to `class`, whatever its qualifiers.
    fn is_instance_pointer(&self, method_type: Node<'_>, class: &str) -> bool {
        let Some(ty) = children(method_type).find(|c| c.kind() == "type_name") else {
            return false;
        };
        if method_type.has_error() {
            return false;
        }
        let mut parts: Vec<_> = children(ty)
            .filter(|c| {
                c.is_named()
                    && !matches!(
                        c.kind(),
                        "type_qualifier" | "protocol_qualifier" | "comment"
                    )
            })
            .collect();
        // The grammar can parse these leading specifiers as type names.
        if parts.len() == 3
            && matches!(
                read(parts[0], self.source).as_str(),
                "nonnull" | "null_unspecified"
            )
        {
            parts.remove(0);
        }
        matches!(parts[..], [name, pointer]
            if name.kind() == "type_identifier"
                && read(name, self.source) == class
                && pointer.kind() == "abstract_pointer_declarator"
                && pointer.child_by_field_name("declarator").is_none())
    }
}
/// What the message-send pass knows about one method body (#6104).
struct BodyScope<'a> {
    caller: &'a str,
    container: &'a str,
    /// The method's sigil, `-` or `+`.
    kind: &'a str,
    /// The name of the class that holds the method.
    class_name: Option<&'a str>,
    declared: &'a HashMap<usize, (String, String)>,
    /// Class label -> id, for the classes this file declares.
    classes: &'a HashMap<String, String>,
    /// Class id -> its base class id.
    bases: &'a HashMap<String, String>,
    /// `(owner, selector)` of every method this file declares.
    names: &'a HashSet<(String, String)>,
}
pub fn extract_objc(path: &Path) -> Result<Value> {
    let mut source = match super::base::read_source_bytes(path, true) {
        Ok(s) => s.to_vec(),
        Err(e) => return Ok(json!({"nodes":[],"edges":[],"error":io_compat::read_error(&e,path)})),
    };
    // A directive in a CR-only source file would otherwise consume the
    // whole file (Graphify 0.9.131, #6114).
    if source.contains(&b'\r') && !source.contains(&b'\n') {
        for byte in &mut source {
            if *byte == b'\r' {
                *byte = b'\n';
            }
        }
    }
    for marker in [
        b"NS_ASSUME_NONNULL_BEGIN".as_slice(),
        b"NS_ASSUME_NONNULL_END".as_slice(),
    ] {
        let mut start = 0;
        while let Some(offset) = source[start..]
            .windows(marker.len())
            .position(|s| s == marker)
        {
            let begin = start + offset;
            source[begin..begin + marker.len()].fill(b' ');
            start = begin + marker.len();
        }
    }
    let mut parser = tree_sitter::Parser::new();
    if let Err(e) = parser.set_language(&crate::grammar!(
        "grammar-objc",
        "tree_sitter_objc",
        tree_sitter_objc::LANGUAGE
    )?) {
        return Ok(json!({"nodes":[],"edges":[],"error":e.to_string()}));
    }
    let Some(tree) = crate::extractors::base::parse_within_depth(&mut parser, &source) else {
        return Ok(json!({"nodes":[],"edges":[],"error":"Objective-C parse cancelled"}));
    };
    let text = fsutil::path_string(path);
    let file = make_id([fsutil::path_string(path).as_str()]);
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
        raw_calls: vec![],
        types: Map::new(),
        fields: Map::new(),
        selectors: HashMap::new(),
        siblings: HashMap::new(),
        calls: HashSet::new(),
        accesses: HashSet::new(),
        method_groups: Default::default(),
    };
    scan_method_groups(
        tree.root_node(),
        &source,
        &ex.stem.clone(),
        None,
        &mut ex.method_groups,
    );
    ex.method_groups.retain(|_, names| names.len() >= 2);
    ex.node(&file, &name, 1);
    let macro_enums = macro_enum_members(tree.root_node(), &source, &mut parser);
    ex.walk(tree.root_node(), None)?;
    for (name, line, members) in &macro_enums {
        ex.emit_enum_members(name, *line, members);
    }
    let classes: HashMap<String, String> = ex
        .nodes
        .iter()
        .filter(|n| n["_callable_class"] == true)
        .filter_map(|n| {
            Some((
                n["label"].as_str()?.to_string(),
                n["id"].as_str()?.to_string(),
            ))
        })
        .collect();
    let class_names: HashMap<String, String> = ex
        .nodes
        .iter()
        .filter(|n| n["_callable_class"] == true)
        .filter_map(|n| {
            Some((
                n["id"].as_str()?.to_string(),
                n["label"].as_str()?.to_string(),
            ))
        })
        .collect();
    let bases: HashMap<String, String> = ex
        .edges
        .iter()
        .filter(|e| e["relation"] == "inherits")
        .filter_map(|e| {
            Some((
                e["source"].as_str()?.to_string(),
                e["target"].as_str()?.to_string(),
            ))
        })
        .collect();
    // The cross-file index lacks arity and method kind: a local declaration
    // rejected on those grounds is not retried there.
    let names: HashSet<(String, String)> = ex
        .selectors
        .keys()
        .map(|(owner, _, parts, _)| (owner.clone(), parts.concat()))
        .collect();
    for body in &ex.bodies {
        ex.siblings
            .entry(body.container.clone())
            .or_default()
            .insert(body.id.clone());
    }
    for body in ex.bodies.clone() {
        let declared = local_var_types(body.node, &source, &mut ex.types);
        let kind = children(body.node)
            .find(|n| matches!(n.kind(), "+" | "-"))
            .map(|n| n.kind())
            .unwrap_or("-");
        let class_name = class_names.get(&body.container).map(String::as_str);
        let scope = BodyScope {
            caller: &body.id,
            container: &body.container,
            kind,
            class_name,
            declared: &declared,
            classes: &classes,
            bases: &bases,
            names: &names,
        };
        let own = if kind == "+" { "+" } else { "-" };
        let mut dots = HashMap::from([("self".to_string(), own)]);
        if let Some(class) = class_name {
            dots.insert(class.to_string(), "+");
        }
        ex.walk_calls(body.node, &scope, &mut HashMap::new(), &mut dots)?;
    }
    let mut result = json!({"nodes":ex.nodes,"edges":ex.edges,"raw_calls":ex.raw_calls,"input_tokens":0,"output_tokens":0});
    if !ex.types.is_empty() {
        result["objc_type_table"] = json!({"path":ex.path,"table":ex.types});
    }
    for table in ex.fields.values_mut() {
        table
            .as_object_mut()
            .unwrap()
            .retain(|_, v| v.as_str().is_some_and(|s| !s.is_empty()));
    }
    ex.fields.retain(|_, v| !v.as_object().unwrap().is_empty());
    if !ex.fields.is_empty() {
        result["objc_field_types"] = json!({"path":ex.path,"tables":ex.fields});
    }
    Ok(result)
}
#[cfg(test)]
mod tests {
    #[test]
    #[cfg(feature = "grammar-objc")]
    fn grammar_matches_reference() {
        let l: tree_sitter::Language = tree_sitter_objc::LANGUAGE.into();
        assert_eq!(l.node_kind_count(), 588);
        assert_eq!(l.parse_state_count(), 6799);
        assert_eq!(l.abi_version(), 14);
    }
}
