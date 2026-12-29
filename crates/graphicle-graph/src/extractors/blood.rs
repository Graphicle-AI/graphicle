// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/blood.py, graphify/extractors/blood_ts.py
//! Port of the Blood extractor (Graphify 0.9.135 to 0.9.137): files,
//! namespaces, functions, types with their methods and variants, constants,
//! tests, calls and the type references of signatures and fields.
//!
//! Code files are read from the parse tree of the vendored grammar. Upstream
//! keeps a pattern-based reader of the same schema for installations without
//! that grammar and for manifest files (`package.blood`, `workspace.blood`,
//! migrations); the grammar is always linked here, so
//! [`extract_blood_text`] serves the manifests, and a file the parser gives
//! no tree for. No walk recurses, so a deeply nested file needs no depth
//! limit.
use super::base::{
    checkpoint, each_child, file_stem, in_time, make_id, parse, read_source_text, read_text,
    read_text_range,
};
use super::css::is_word;
use crate::{detect_types::py_space, fsutil, io_compat, path_syntax};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::LazyLock,
};
use tree_sitter::Node;

/// `_BLOOD_KEYWORDS`: words before a `(` that are no function name.
const KEYWORDS: &[&str] = &[
    "if",
    "else",
    "while",
    "for",
    "match",
    "loop",
    "return",
    "let",
    "const",
    "fn",
    "struct",
    "enum",
    "trait",
    "impl",
    "type",
    "test",
    "prop",
    "needs",
    "fails",
    "provide",
    "where",
    "requires",
    "ensures",
    "from",
    "defer",
    "errdefer",
    "move",
    "mut",
    "view",
    "as",
    "in",
    "is",
    "break",
    "continue",
    "and",
    "or",
    "not",
    "true",
    "false",
    "self",
    "Self",
    "recur",
    "namespace",
    "race",
    "linear",
    "pub",
    "extern",
    "export",
    "async",
    "unsafe",
    "await",
    "yield",
    "throw",
    "catch",
    "service",
    "layer",
    "bundle",
];
/// The words that start an item in the text (`_ITEM_RE`).
const ITEM_WORDS: &[&str] = &[
    "fn",
    "struct",
    "enum",
    "trait",
    "impl",
    "const",
    "type",
    "service",
    "layer",
    "bundle",
    "namespace",
    "test",
    "prop",
];

/// `_TEST_NAME_RE`, at the start of the text it is given and past its
/// leading whitespace.
static TEST_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\A"((?:\\.|[^"\\\n])*)""#).unwrap());

// ---- identifiers and paths in text ----

fn ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

/// The end of the run of word characters at `at`.
fn word_end(text: &str, at: usize) -> usize {
    text[at..]
        .find(|c| !is_word(c))
        .map_or(text.len(), |length| at + length)
}

/// The first position from `at` that holds no whitespace.
fn skip_space(text: &str, at: usize) -> usize {
    match text.get(at..) {
        Some(rest) => rest.find(|c| !py_space(c)).map_or(text.len(), |n| at + n),
        None => at,
    }
}

/// `_SEG` at `at`: an identifier, `r#` before it included. Its end.
fn segment(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let name = if bytes.get(at..)?.starts_with(b"r#")
        && bytes.get(at + 2).is_some_and(|b| ident_start(*b))
    {
        at + 2
    } else {
        at
    };
    bytes
        .get(name)
        .is_some_and(|b| ident_start(*b))
        .then(|| word_end(text, name))
}

/// `_SEG(?:\._SEG)*` at `at`; with `spaced`, whitespace may stand around the
/// dots. Its end.
fn dotted(text: &str, at: usize, spaced: bool) -> Option<usize> {
    let mut end = segment(text, at)?;
    loop {
        let dot = if spaced { skip_space(text, end) } else { end };
        if text.as_bytes().get(dot) != Some(&b'.') {
            return Some(end);
        }
        let next = if spaced {
            skip_space(text, dot + 1)
        } else {
            dot + 1
        };
        match segment(text, next) {
            Some(after) => end = after,
            None => return Some(end),
        }
    }
}

/// `_unraw`: the text without the `r#` of raw identifiers.
fn unraw(text: &str) -> String {
    text.replace("r#", "")
}

/// Whether the first character is a capital (`name[:1].isupper()`).
fn capital(name: &str) -> bool {
    name.chars().next().is_some_and(char::is_uppercase)
}

/// `_simple_type_name`: `Vec<User>` is `Vec`, `a.b.Type` is `Type`.
fn simple_type_name(text: &str) -> String {
    let at = skip_space(text, 0);
    let Some(first) = segment(text, at) else {
        return String::new();
    };
    let end = text[first..]
        .find(|c| !is_word(c) && c != '.' && c != '#')
        .map_or(text.len(), |length| first + length);
    let name = unraw(&text[at..end]);
    name.rsplit('.').next().unwrap_or("").to_string()
}

/// The type names a signature or field region holds (`_TYPE_TOK_RE`): the
/// last segment of every path that starts with a capital.
fn type_names(region: &str) -> Vec<String> {
    let bytes = region.as_bytes();
    let (mut at, mut names) = (0, vec![]);
    while at < bytes.len() {
        in_time();
        match dotted(region, at, false) {
            Some(end) => {
                let path = unraw(&region[at..end]);
                let name = path.rsplit('.').next().unwrap_or("");
                if capital(name) {
                    names.push(name.to_string());
                }
                at = end;
            }
            None => at += 1,
        }
        while !region.is_char_boundary(at) {
            at += 1;
        }
    }
    names
}

// ---- the graph both readers fill ----

/// What a callee is called from: a named node or a call for the cross-file
/// passes.
struct Call {
    callee: String,
    member: bool,
    line: usize,
    /// The dotted path of a call that is nothing but identifiers.
    path: Option<Vec<String>>,
}

struct Graph {
    path: String,
    stem: String,
    file: String,
    nodes: Vec<Value>,
    edges: Vec<Value>,
    raw_calls: Vec<Value>,
    seen: HashSet<String>,
    seen_edges: HashSet<(String, String, String)>,
    /// Free functions of the file by name; `None` for a name declared twice.
    free_functions: HashMap<String, Option<String>>,
    /// Types of the file by name; `None` for a name two nodes share.
    types: HashMap<String, Option<String>>,
    /// (node, names of types, line, context) of each signature and body of
    /// fields, linked once every type is known.
    references: Vec<(String, Vec<String>, usize, &'static str)>,
}

impl Graph {
    fn new(path: &Path) -> Self {
        let text = fsutil::path_string(path);
        let file = make_id([text.as_str()]);
        let parts = path_syntax::posix_parts(&text);
        let name = path_syntax::posix_name(&parts).to_string();
        let mut graph = Self {
            path: text,
            stem: file_stem(path),
            file: file.clone(),
            nodes: vec![],
            edges: vec![],
            raw_calls: vec![],
            seen: HashSet::new(),
            seen_edges: HashSet::new(),
            free_functions: HashMap::new(),
            types: HashMap::new(),
            references: vec![],
        };
        graph.node(&file, &name, 1);
        graph
    }
    fn id(&self, name: &str) -> String {
        make_id([self.stem.as_str(), name])
    }
    fn node(&mut self, id: &str, label: &str, line: usize) {
        if self.seen.insert(id.to_string()) {
            self.nodes.push(json!({
                "id": id, "label": label, "file_type": "code",
                "source_file": self.path, "source_location": format!("L{line}"),
            }));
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
        let key = (source.into(), target.into(), relation.into());
        if !self.seen_edges.insert(key) {
            return;
        }
        let mut edge = json!({
            "source": source, "target": target, "relation": relation,
            "confidence": "EXTRACTED", "source_file": self.path,
            "source_location": format!("L{line}"), "weight": 1.0,
        });
        if let Some(context) = context {
            edge["context"] = json!(context);
        }
        self.edges.push(edge);
    }
    fn namespace(&mut self, name: &str, line: usize) -> String {
        let id = make_id([self.stem.as_str(), "namespace", name]);
        self.node(&id, name, line);
        let file = self.file.clone();
        self.edge(&file, &id, "contains", line, None);
        id
    }
    /// A named item `container` holds.
    fn item(&mut self, name: &str, container: &str, line: usize) -> String {
        let id = self.id(name);
        self.node(&id, name, line);
        self.edge(container, &id, "contains", line, None);
        id
    }
    fn declare_type(&mut self, name: &str, id: &str) {
        match self.types.get_mut(name) {
            Some(known) if known.as_deref() != Some(id) => *known = None,
            Some(_) => {}
            None => {
                self.types.insert(name.into(), Some(id.into()));
            }
        }
    }
    /// A type named by an `impl` or by a dotted function name.
    fn owner(&mut self, name: &str, line: usize) -> String {
        let id = self.id(name);
        self.node(&id, name, line);
        self.declare_type(name, &id);
        id
    }
    fn method(&mut self, owner: &str, name: &str, line: usize) -> String {
        let id = make_id([owner, name]);
        self.node(&id, &format!(".{name}()"), line);
        self.edge(owner, &id, "method", line, None);
        id
    }
    /// `fn` with the segments `parts` as its name. `fn std.Ordering.then()`
    /// is the method `then` of `Ordering`, `fn std.num.by_key()` the free
    /// function `by_key`.
    fn function(
        &mut self,
        parts: &[String],
        container: &str,
        in_type: bool,
        line: usize,
    ) -> String {
        let name = &parts[parts.len() - 1];
        if in_type {
            return self.method(container, name, line);
        }
        if parts.len() >= 2 && capital(&parts[parts.len() - 2]) {
            let owner = self.owner(&parts[parts.len() - 2], line);
            return self.method(&owner, name, line);
        }
        let id = self.id(name);
        self.node(&id, &format!("{name}()"), line);
        self.edge(container, &id, "contains", line, None);
        self.free_functions
            .entry(name.clone())
            .and_modify(|known| *known = None)
            .or_insert_with(|| Some(id.clone()));
        id
    }
    fn implements(&mut self, id: &str, name: &str, line: usize) {
        let same = self.id(name);
        let target = if self.seen.contains(&same) {
            same
        } else {
            make_id([name])
        };
        self.node(&target, name, line);
        self.edge(id, &target, "implements", line, Some("impl"));
    }
    fn test(&mut self, kind: &str, name: &str, module: &str, line: usize) -> String {
        let number = line.to_string();
        let key = if name.is_empty() { &number } else { name };
        let id = make_id([self.stem.as_str(), kind, key]);
        self.node(&id, &format!("{kind} \"{name}\""), line);
        self.edge(module, &id, "contains", line, None);
        id
    }
    /// A bare call of a free function the file declares once is an edge; the
    /// rest is left to the passes over all files.
    fn call(&mut self, caller: &str, call: Call) {
        if !call.member
            && let Some(Some(target)) = self.free_functions.get(&call.callee)
            && target != caller
        {
            let target = target.clone();
            self.edge(caller, &target, "calls", call.line, Some("call"));
            return;
        }
        let mut raw = json!({
            "caller_nid": caller, "callee": call.callee, "is_member_call": call.member,
            "source_file": self.path, "source_location": format!("L{}", call.line),
        });
        if let Some(path) = call.path.filter(|path| call.member && path.len() >= 2) {
            raw["blood_path"] = json!(path);
        }
        self.raw_calls.push(raw);
    }
    fn finish(mut self) -> Value {
        for (source, names, line, context) in std::mem::take(&mut self.references) {
            for name in names {
                if let Some(Some(target)) = self.types.get(&name)
                    && *target != source
                {
                    let target = target.clone();
                    self.edge(&source, &target, "references", line, Some(context));
                }
            }
        }
        json!({
            "nodes": self.nodes, "edges": self.edges, "input_tokens": 0, "output_tokens": 0,
            "raw_calls": self.raw_calls,
        })
    }
}

// ---- the parse tree ----

fn named(node: Node<'_>) -> Vec<Node<'_>> {
    each_child(node).filter(Node::is_named).collect()
}

fn is_name(node: &Node<'_>) -> bool {
    matches!(node.kind(), "identifier" | "raw_identifier")
}

/// The named children in the `name` field, in order.
fn name_nodes(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.children_by_field_name("name", &mut cursor)
        .filter(Node::is_named)
        .collect()
}

fn name_segments(node: Node<'_>, source: &[u8]) -> Vec<String> {
    name_nodes(node)
        .into_iter()
        .filter(is_name)
        .map(|name| unraw(&read_text(name, source)))
        .collect()
}

/// The name of a `namespace_item`, which has no `name` field.
fn namespace_name(node: Node<'_>, source: &[u8]) -> String {
    each_child(node)
        .filter(is_name)
        .map(|name| unraw(&read_text(name, source)))
        .collect::<Vec<_>>()
        .join(".")
}

/// The line of the item's keyword: an attribute or `pub` can stand on an
/// earlier line.
fn keyword_line(node: Node<'_>, keyword: &str, source: &[u8]) -> usize {
    each_child(node)
        .find(|c| !c.is_named() && super::base::node_bytes(*c, source) == keyword.as_bytes())
        .unwrap_or(node)
        .start_position()
        .row
        + 1
}

/// The identifier of each `path_segment` of `path`, where it has one.
fn path_names(path: Node<'_>) -> impl Iterator<Item = Option<Node<'_>>> {
    each_child(path)
        .filter(|segment| segment.kind() == "path_segment")
        .map(|segment| each_child(segment).find(is_name))
}

/// `_pure_path_segments`: the identifiers of a callee that is a path and
/// nothing else (`Cart.new`, `std.num.by_key`); `None` as soon as a part is a
/// call, an index or a parenthesis.
fn pure_path(callee: Node<'_>, source: &[u8]) -> Option<Vec<String>> {
    let text = |node: Node<'_>| unraw(&read_text(node, source));
    let mut node = callee;
    // The members read so far, from the last to the first.
    let mut members = vec![];
    let mut path = loop {
        match node.kind() {
            "member_expr" => {
                members.push(text(node.child_by_field_name("property").filter(is_name)?));
                node = node.child_by_field_name("object")?;
            }
            "primary" => {
                let mut parts = each_child(node).filter(Node::is_named);
                node = parts.next().filter(|_| parts.next().is_none())?;
            }
            "path" => {
                let names = path_names(node)
                    .map(|name| name.map(text))
                    .collect::<Option<Vec<_>>>()?;
                if names.is_empty() {
                    return None;
                }
                break names;
            }
            _ if is_name(&node) => break vec![text(node)],
            _ => return None,
        }
    };
    path.extend(members.into_iter().rev());
    Some(path)
}

/// `_callee`: what a call expression calls; `None` when it has no name to
/// bind (the result of a call or an index).
fn callee(function: Node<'_>, source: &[u8], line: usize) -> Option<Call> {
    let (name, member) = if function.kind() == "member_expr" {
        let property = function.child_by_field_name("property").filter(is_name)?;
        (property, true)
    } else {
        let path = if function.kind() == "primary" {
            each_child(function).find(|c| c.kind() == "path")?
        } else {
            function
        };
        if path.kind() != "path" {
            return None;
        }
        let names = path_names(path).flatten().collect::<Vec<_>>();
        (*names.last()?, names.len() > 1)
    };
    let text = unraw(&read_text(name, source));
    // `r#type()` is a name, not the keyword.
    if text.is_empty() || (name.kind() != "raw_identifier" && KEYWORDS.contains(&text.as_str())) {
        return None;
    }
    Some(Call {
        callee: text,
        member,
        line,
        path: member.then(|| pure_path(function, source)).flatten(),
    })
}

/// `_find_body_block`: the body of a function or test. A clause that ends in
/// a call (`requires end <= b.len() { ... }`) takes the body as the trailing
/// block of that call; it is then the outermost block that ends where the
/// item ends. A declaration without a body has none.
fn body_block(item: Node<'_>) -> Option<Node<'_>> {
    if let Some(body) = item.child_by_field_name("body") {
        return Some(body);
    }
    let end = item.end_byte();
    let mut found: Option<Node<'_>> = None;
    let mut waiting = vec![item];
    while let Some(node) = waiting.pop() {
        for child in each_child(node) {
            if child.kind() == "block"
                && child.end_byte() == end
                && found.is_none_or(|known| child.start_byte() < known.start_byte())
            {
                found = Some(child);
            }
            waiting.push(child);
        }
    }
    found
}

/// The bodies whose calls are read once every free function is known.
type Bodies<'t> = Vec<(String, Node<'t>)>;

/// The items of the file, or the functions of a type's body.
fn walk<'t>(
    graph: &mut Graph,
    items: &[Node<'t>],
    container: &str,
    in_type: bool,
    source: &[u8],
    bodies: &mut Bodies<'t>,
) {
    let functions = |item: Node<'t>| {
        each_child(item)
            .filter(|c| c.kind() == "fn_item")
            .collect::<Vec<_>>()
    };
    for &item in items {
        match item.kind() {
            "namespace_item" => {
                let name = namespace_name(item, source);
                graph.namespace(&name, keyword_line(item, "namespace", source));
            }
            "fn_item" => {
                let parts = name_segments(item, source);
                if parts.is_empty() {
                    continue;
                }
                let line = keyword_line(item, "fn", source);
                let body = body_block(item);
                let id = graph.function(&parts, container, in_type, line);
                let start = name_nodes(item)
                    .last()
                    .map_or(item.start_byte(), Node::end_byte);
                let end = body.map_or(item.end_byte(), |body| body.start_byte());
                let names = type_names(&read_text_range(start, end, source));
                graph
                    .references
                    .push((id.clone(), names, line, "signature_type"));
                if let Some(body) = body {
                    bodies.push((id, body));
                }
            }
            kind @ ("struct_item" | "enum_item" | "trait_item" | "service_item" | "layer_item"
            | "bundle_item") => {
                let parts = name_segments(item, source);
                let Some(name) = parts.last() else {
                    continue;
                };
                let line = keyword_line(item, kind.trim_end_matches("_item"), source);
                let id = graph.item(name, container, line);
                graph.declare_type(name, &id);
                if !matches!(kind, "struct_item" | "enum_item") {
                    walk(graph, &functions(item), &id, true, source, bodies);
                    continue;
                }
                if kind == "enum_item" {
                    for variant in each_child(item).filter(|c| c.kind() == "variant") {
                        if let Some(name) = name_segments(variant, source).first() {
                            let line = variant.start_position().row + 1;
                            let variant = make_id([id.as_str(), name]);
                            graph.node(&variant, name, line);
                            graph.edge(&id, &variant, "case_of", line, None);
                        }
                    }
                }
                let start = name_nodes(item)
                    .last()
                    .map_or(item.start_byte(), Node::end_byte);
                let names = type_names(&read_text_range(start, item.end_byte(), source));
                graph.references.push((id, names, line, "field_type"));
            }
            "impl_item" => {
                let name = item
                    .child_by_field_name("type")
                    .map(|node| simple_type_name(&read_text(node, source)))
                    .unwrap_or_default();
                if name.is_empty() {
                    continue;
                }
                let line = keyword_line(item, "impl", source);
                let id = graph.owner(&name, line);
                if let Some(node) = item.child_by_field_name("trait") {
                    let name = simple_type_name(&read_text(node, source));
                    if !name.is_empty() {
                        graph.implements(&id, &name, line);
                    }
                }
                walk(graph, &functions(item), &id, true, source, bodies);
            }
            kind @ ("const_item" | "type_item") => {
                let parts = name_segments(item, source);
                let Some(name) = parts.first() else {
                    continue;
                };
                let line = keyword_line(item, kind.trim_end_matches("_item"), source);
                let id = graph.item(name, container, line);
                if kind == "type_item" {
                    graph.declare_type(name, &id);
                }
            }
            "test_item" => {
                let first = each_child(item).next().map(|c| read_text(c, source));
                let kind = if first.as_deref() == Some("prop") {
                    "prop"
                } else {
                    "test"
                };
                let name = item
                    .child_by_field_name("name")
                    .and_then(|node| test_name(&read_text(node, source)).map(|(name, _)| name))
                    .unwrap_or_default();
                let line = keyword_line(item, kind, source);
                // Tests hang off the module, which is the container here: an
                // item list with tests is the file's.
                let id = graph.test(kind, &name, container, line);
                if let Some(body) = body_block(item) {
                    bodies.push((id, body));
                }
            }
            _ => {}
        }
    }
}

/// `_TEST_NAME_RE.match`: the quoted name `text` starts with, whitespace
/// before it aside, and where it ends.
fn test_name(text: &str) -> Option<(String, usize)> {
    let at = skip_space(text, 0);
    let found = TEST_NAME.captures(&text[at..])?;
    Some((found[1].to_string(), at + found[0].len()))
}

/// The text of the file, or the result that says why it was not read.
fn read(path: &Path) -> Result<String, Value> {
    read_source_text(path, false)
        .map_err(|error| json!({"nodes":[],"edges":[],"error":io_compat::read_error(&error, path)}))
}

/// Extracts one `.blood` file.
pub fn extract_blood(path: &Path) -> Value {
    let text = match read(path) {
        Ok(text) => text,
        Err(failed) => return failed,
    };
    let mut parser = tree_sitter::Parser::new();
    if parser
        .set_language(&graphicle_tree_sitter_blood::LANGUAGE.into())
        .is_err()
    {
        return extract_text(path, &text);
    }
    let Some(tree) = parse(&mut parser, &text) else {
        return extract_text(path, &text);
    };
    let source = text.as_bytes();
    let top = named(tree.root_node());
    if top.iter().any(|item| item.kind() == "manifest_item") {
        return extract_text(path, &text);
    }
    let mut graph = Graph::new(path);
    // The file's namespace holds its items, unless a `{` opens before it.
    let module = top
        .iter()
        .find(|item| item.kind() == "namespace_item")
        .filter(|item| !source[..item.start_byte()].contains(&b'{'))
        .map_or_else(
            || graph.file.clone(),
            |item| {
                let name = namespace_name(*item, source);
                make_id([graph.stem.as_str(), "namespace", &name])
            },
        );
    let mut bodies = vec![];
    walk(&mut graph, &top, &module, false, source, &mut bodies);
    for (caller, body) in bodies {
        let mut waiting = vec![body];
        while let Some(node) = waiting.pop() {
            for child in each_child(node) {
                if matches!(child.kind(), "call_expr" | "generic_call_expr")
                    && let Some(function) = child.child_by_field_name("function")
                    && let Some(call) = callee(function, source, child.start_position().row + 1)
                {
                    graph.call(&caller, call);
                }
                waiting.push(child);
            }
        }
    }
    graph.finish()
}

// ---- the text ----

/// The position of the bracket that closes the `open` at `at`, or `end`.
fn closing(text: &str, at: usize, end: usize, open: u8, close: u8) -> usize {
    let bytes = text.as_bytes();
    let mut depth = 0i64;
    for (i, &byte) in bytes.iter().enumerate().take(end).skip(at) {
        in_time();
        if byte == open {
            depth += 1;
        } else if byte == close {
            depth -= 1;
            if depth == 0 {
                return i;
            }
        }
    }
    end
}

/// `_match_angle`: [`closing`] for the generic list at `at`, where the `>` of
/// an arrow does not count.
fn closing_angle(text: &str, at: usize, end: usize) -> usize {
    let bytes = text.as_bytes();
    let (mut i, mut depth) = (at, 0i64);
    while i < end {
        in_time();
        match bytes[i] {
            b'-' if bytes.get(i + 1) == Some(&b'>') => i += 1,
            b'<' => depth += 1,
            b'>' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    end
}

/// `_expr_end`: where the statement at `at` ends: behind a `;` or at a line
/// end outside brackets, or at the bracket that closes the enclosing group.
fn statement_end(text: &str, at: usize, end: usize) -> usize {
    let bytes = text.as_bytes();
    let (mut i, mut depth) = (at, 0i64);
    while i < end {
        in_time();
        match bytes[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' if depth == 0 => return i,
            b')' | b']' | b'}' => depth -= 1,
            b';' if depth == 0 => return i + 1,
            b'\n' if depth == 0 => return i,
            _ => {}
        }
        i += 1;
    }
    end
}

/// `_prev_word`: the word before `at`, whitespace between them aside.
fn word_before(text: &str, at: usize) -> &str {
    let before = text[..at].trim_end_matches(py_space);
    let start = before.trim_end_matches(is_word).len();
    &before[start..]
}

/// `_find_fn_body` from behind a function's name: the span to read for calls
/// (inside the braces, or an `= expr` body) and where the next item can
/// start. The braces of `needs`, `fails` and `provide` are not the body.
fn text_body(text: &str, at: usize, end: usize) -> (Option<(usize, usize)>, usize) {
    let bytes = text.as_bytes();
    let is = |i: usize, byte: u8| i < end && bytes[i] == byte;
    let skip = |at: usize| skip_space(&text[..end], at);
    let mut i = skip(at);
    if is(i, b'<') {
        i = skip(closing_angle(text, i, end) + 1);
    }
    if is(i, b'(') {
        i = closing(text, i, end, b'(', b')') + 1;
    }
    while i < end {
        in_time();
        match bytes[i] {
            b'{' => {
                let close = closing(text, i, end, b'{', b'}');
                if matches!(word_before(text, i), "needs" | "fails" | "provide") {
                    i = close + 1;
                    continue;
                }
                return (Some((i + 1, close)), close + 1);
            }
            b';' => return (None, i + 1),
            b'}' => return (None, i),
            b'=' if bytes.get(i + 1) != Some(&b'=')
                && !(i > 0 && matches!(bytes[i - 1], b'!' | b'<' | b'>' | b'=')) =>
            {
                let stop = statement_end(text, i + 1, end);
                return (Some((i + 1, stop)), stop);
            }
            _ => {}
        }
        i += 1;
    }
    (None, end)
}

/// The text with comments, strings and characters replaced by spaces of the
/// same length, line ends kept: a bracket inside one opens nothing.
fn blanked(text: &str) -> String {
    static BLANK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?s)//[^\n]*",
            r#"|"""(?:\\.|[^\\])*?""""#,
            r#"|"(?:\\.|[^"\\\n])*""#,
            r"|'(?:\\.|[^'\\\n])'",
        ))
        .unwrap()
    });
    let mut bytes = text.as_bytes().to_vec();
    let mut blank = |start: usize, end: usize| {
        for byte in &mut bytes[start..end] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    // A leading `#!` line is a comment too.
    let mut at = 0;
    if text.starts_with("#!") {
        at = text.find('\n').unwrap_or(text.len());
        blank(0, at);
    }
    let body = &text[at..];
    for found in BLANK.find_iter(body) {
        checkpoint();
        blank(at + found.start(), at + found.end());
    }
    // Whole characters were replaced, so this is UTF-8.
    String::from_utf8(bytes).unwrap_or_default()
}

/// The words of `text[at..end]` that are whole words of the text and in
/// `words`; one after `r#` counts only if `raw`. Start and end.
fn next_word<'w>(
    text: &str,
    at: usize,
    end: usize,
    words: &[&'w str],
    raw: bool,
) -> Option<(usize, usize, &'w str)> {
    let text = &text[..end];
    let mut at = at.min(end);
    if text[..at].chars().next_back().is_some_and(is_word) {
        at = word_end(text, at);
    }
    loop {
        in_time();
        let start = at + text[at..].find(is_word)?;
        at = word_end(text, start);
        if let Some(word) = words.iter().find(|word| **word == &text[start..at])
            && (raw || !text[..start].ends_with("r#"))
        {
            return Some((start, at, word));
        }
    }
}

/// `_DOTTED_RE.match`: the path at `at`, whitespace before it aside; its
/// segments and end.
fn text_path(text: &str, at: usize, end: usize) -> Option<(Vec<String>, usize)> {
    let text = &text[..end];
    let start = skip_space(text, at);
    let stop = dotted(text, start, false)?;
    let path = unraw(&text[start..stop]);
    Some((path.split('.').map(str::to_string).collect(), stop))
}

/// A stretch of items still to read: from, to, what holds them, and whether
/// that is a type.
type Items = (usize, usize, String, bool);

struct TextReader<'a> {
    text: &'a str,
    /// [`blanked`] of `text`: the same offsets.
    code: String,
    /// The offsets of the line ends.
    lines: Vec<usize>,
    graph: Graph,
    module: String,
    bodies: Vec<(String, usize, usize)>,
}

impl TextReader<'_> {
    fn line(&self, at: usize) -> usize {
        self.lines.partition_point(|end| *end < at) + 1
    }
    fn find(&self, byte: u8, at: usize, end: usize) -> Option<usize> {
        let found = self.code.as_bytes().get(at..end)?;
        found.iter().position(|b| *b == byte).map(|n| at + n)
    }

    /// Reads the items of one level; the body of a type that holds functions
    /// goes on the list and is read before the rest of its level.
    fn items(&mut self, start: usize) {
        let mut waiting: Vec<Items> = vec![(start, self.code.len(), self.module.clone(), false)];
        while let Some((at, end, container, in_type)) = waiting.pop() {
            let Some((next, inner)) = self.item(at, end, &container, in_type) else {
                continue;
            };
            waiting.push((next, end, container, in_type));
            if let Some((start, stop, id)) = inner {
                waiting.push((start, stop, id, true));
            }
        }
    }

    /// Reads the next item of `at..end`: where the search goes on, and the
    /// body of functions to read first. `None` when there is no item left.
    #[allow(clippy::type_complexity)]
    fn item(
        &mut self,
        at: usize,
        end: usize,
        container: &str,
        in_type: bool,
    ) -> Option<(usize, Option<(usize, usize, String)>)> {
        if at >= end {
            return None;
        }
        let (start, word_end, word) = next_word(&self.code, at, end, ITEM_WORDS, false)?;
        let line = self.line(start);
        let path = text_path(&self.code, word_end, end);
        let skip = |code: &str, at: usize| skip_space(&code[..end], at);
        match word {
            "namespace" => {
                let Some((parts, stop)) = path else {
                    return Some((word_end, None));
                };
                self.graph.namespace(&parts.join("."), line);
                Some((statement_end(&self.code, stop, end), None))
            }
            "fn" => {
                let Some((parts, stop)) = path else {
                    return Some((word_end, None));
                };
                let (body, next) = text_body(&self.code, stop, end);
                let id = self.graph.function(&parts, container, in_type, line);
                let until = body.map_or(next, |(start, _)| start).min(self.code.len());
                let names = type_names(&self.code[stop..until.max(stop)]);
                self.graph
                    .references
                    .push((id.clone(), names, line, "signature_type"));
                if let Some((start, stop)) = body {
                    self.bodies.push((id, start, stop));
                }
                Some((next.max(word_end), None))
            }
            "struct" | "enum" | "trait" | "service" | "layer" | "bundle" => {
                let Some((parts, stop)) = path else {
                    return Some((word_end, None));
                };
                let name = &parts[parts.len() - 1];
                let id = self.graph.item(name, container, line);
                self.graph.declare_type(name, &id);
                let mut from = skip(&self.code, stop);
                if from < end && self.code.as_bytes()[from] == b'<' {
                    from = closing_angle(&self.code, from, end) + 1;
                }
                let semicolon = self.find(b';', from, end);
                let Some(open) = self
                    .find(b'{', from, end)
                    .filter(|open| semicolon.is_none_or(|semicolon| *open < semicolon))
                else {
                    let next = semicolon.map_or(from.max(word_end), |at| at + 1);
                    return Some((next, None));
                };
                let close = closing(&self.code, open, end, b'{', b'}');
                if word == "enum" {
                    self.variants(open + 1, close, &id);
                }
                if matches!(word, "struct" | "enum") {
                    let names = type_names(&self.code[(open + 1).min(close)..close]);
                    self.graph.references.push((id, names, line, "field_type"));
                    return Some((close + 1, None));
                }
                Some((close + 1, Some((open + 1, close, id))))
            }
            "impl" => {
                let mut from = skip(&self.code, word_end);
                if from < end && self.code.as_bytes()[from] == b'<' {
                    from = skip(&self.code, closing_angle(&self.code, from, end) + 1);
                }
                let open = self.find(b'{', from, end);
                let header = self
                    .code
                    .get(from..open.unwrap_or(end))
                    .unwrap_or("")
                    .to_string();
                let (parent, name) = match next_word(&header, 0, header.len(), &["for"], true) {
                    Some((start, stop, _)) => (
                        simple_type_name(&header[..start]),
                        simple_type_name(&header[stop..]),
                    ),
                    None => (String::new(), simple_type_name(&header)),
                };
                if name.is_empty() {
                    return Some((open.map_or(end, |open| open + 1), None));
                }
                let id = self.graph.owner(&name, line);
                if !parent.is_empty() {
                    self.graph.implements(&id, &parent, line);
                }
                let Some(open) = open else {
                    return Some((end, None));
                };
                let close = closing(&self.code, open, end, b'{', b'}');
                Some((close + 1, Some((open + 1, close, id))))
            }
            "test" | "prop" => {
                // The name is a string, blank in the code.
                let (name, after) = test_name(&self.text[word_end..])
                    .map_or((String::new(), word_end), |(name, length)| {
                        (name, word_end + length)
                    });
                let module = self.module.clone();
                let id = self.graph.test(word, &name, &module, line);
                let (body, next) = text_body(&self.code, after.min(end), end);
                if let Some((start, stop)) = body {
                    self.bodies.push((id, start, stop));
                }
                Some((next.max(word_end), None))
            }
            // A constant or a type alias: one identifier.
            _ => {
                let name = skip(&self.code, word_end);
                let Some(stop) = segment(&self.code[..end], name) else {
                    return Some((word_end, None));
                };
                let name = unraw(&self.code[name..stop]);
                let id = self.graph.item(&name, container, line);
                if word == "type" {
                    self.graph.declare_type(&name, &id);
                }
                Some((statement_end(&self.code, stop, end), None))
            }
        }
    }

    /// `_scan_variants`: the first identifier of each part between commas.
    fn variants(&mut self, start: usize, end: usize, id: &str) {
        let (mut depth, mut from, mut parts) = (0i64, start, vec![]);
        for i in start..end {
            match self.code.as_bytes()[i] {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth -= 1,
                b',' if depth == 0 => {
                    parts.push((from, i));
                    from = i + 1;
                }
                _ => {}
            }
        }
        parts.push((from, end));
        for (from, end) in parts {
            in_time();
            if from > end {
                continue;
            }
            let from = skip_space(&self.code[..end], from);
            let Some(stop) = segment(&self.code[..end], from) else {
                continue;
            };
            let name = unraw(&self.code[from..stop]);
            let line = self.line(from);
            let variant = make_id([id, name.as_str()]);
            self.graph.node(&variant, &name, line);
            self.graph.edge(id, &variant, "case_of", line, None);
        }
    }

    /// The `Capitalized { ... }` a manifest starts with: a node, named by the
    /// `name` of a `Package`, and an `imports` edge for each entry of `deps`.
    /// Where the items after it start.
    fn manifest(&mut self) -> usize {
        static DEPS: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\bdeps[\s\x1c-\x1f]*:[\s\x1c-\x1f]*\[").unwrap());
        static NAME: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"\bname[\s\x1c-\x1f]*:[\s\x1c-\x1f]*"([^"\n]+)""#).unwrap()
        });
        let start = skip_space(&self.code, 0);
        if !self
            .code
            .as_bytes()
            .get(start)
            .is_some_and(u8::is_ascii_uppercase)
        {
            return 0;
        }
        let head_end = word_end(&self.code, start);
        let open = skip_space(&self.code, head_end);
        if self.code.as_bytes().get(open) != Some(&b'{') {
            return 0;
        }
        let head = self.code[start..head_end].to_string();
        let end = self.code.len();
        let close = closing(&self.code, open, end, b'{', b'}');
        let line = self.line(start);
        let text = &self.text[..close];
        let label = (head == "Package")
            .then(|| NAME.captures_at(text, open).map(|name| name[1].to_string()))
            .flatten()
            .unwrap_or_else(|| head.clone());
        let id = self.graph.id(&head);
        self.graph.node(&id, &label, line);
        let file = self.graph.file.clone();
        self.graph.edge(&file, &id, "contains", line, None);
        if let Some(list) = DEPS.find_at(&self.code[..close], open) {
            let list = list.end() - 1;
            let list_end = closing(&self.code, list, close, b'[', b']');
            let mut at = list;
            while let Some(name) = NAME.captures_at(&self.text[..list_end], at) {
                checkpoint();
                let whole = name.get(0).map_or(list_end..list_end, |m| m.range());
                let line = self.line(whole.start);
                let package = make_id(["pkg", &name[1]]);
                self.graph.node(&package, &name[1], line);
                self.graph
                    .edge(&id, &package, "imports", line, Some("dependency"));
                at = whole.end;
            }
        }
        close + 1
    }

    /// The calls of a body (`_CALL_RE`): a path before a `(`.
    fn calls(&mut self, caller: &str, start: usize, end: usize) {
        let end = end.min(self.code.len());
        let mut at = start;
        while at < end {
            in_time();
            let code = &self.code[..end];
            let Some(stop) = dotted(code, at, true) else {
                at += 1;
                while !code.is_char_boundary(at) {
                    at += 1;
                }
                continue;
            };
            let open = skip_space(code, stop);
            let found = (code.as_bytes().get(open) == Some(&b'('))
                // `@name(...)` is an attribute.
                .then(|| at == 0 || code.as_bytes()[at - 1] != b'@')
                .filter(|call| *call)
                .and_then(|_| {
                    let path = code[at..stop]
                        .chars()
                        .filter(|c| !py_space(*c))
                        .collect::<String>();
                    let last = path.rsplit('.').next().unwrap_or("");
                    let callee = unraw(last);
                    (last.starts_with("r#") || !KEYWORDS.contains(&callee.as_str())).then(|| Call {
                        member: path.contains('.'),
                        line: self.line(at),
                        path: None,
                        callee,
                    })
                });
            at = stop;
            if let Some(call) = found {
                self.graph.call(caller, call);
            }
        }
    }
}

/// The pattern-based reader (`extractors/blood.py`), which [`extract_blood`]
/// uses for a manifest and for a file without a parse tree.
pub fn extract_blood_text(path: &Path) -> Value {
    match read(path) {
        Ok(text) => extract_text(path, &text),
        Err(failed) => failed,
    }
}

fn extract_text(path: &Path, text: &str) -> Value {
    let code = blanked(text);
    let graph = Graph::new(path);
    let mut reader = TextReader {
        text,
        lines: code
            .bytes()
            .enumerate()
            .filter_map(|(i, byte)| (byte == b'\n').then_some(i))
            .collect(),
        module: graph.file.clone(),
        code,
        graph,
        bodies: vec![],
    };
    // The first `namespace` with a name, unless a `{` opens before it.
    let mut at = 0;
    let namespace = std::iter::from_fn(|| {
        let word = next_word(&reader.code, at, reader.code.len(), &["namespace"], true)?;
        at = word.1;
        Some(word)
    })
    .find_map(|(start, end, _)| {
        let name = skip_space(&reader.code, end);
        let stop = dotted(&reader.code, name, false).filter(|_| name > end)?;
        Some((start, unraw(&reader.code[name..stop])))
    });
    if let Some((start, name)) = namespace
        && !reader.code.as_bytes()[..start].contains(&b'{')
    {
        let line = reader.line(start);
        reader.module = reader.graph.namespace(&name, line);
    }
    let start = reader.manifest();
    reader.items(start);
    for (caller, start, end) in std::mem::take(&mut reader.bodies) {
        reader.calls(&caller, start, end);
    }
    reader.graph.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(result: &Value) -> Vec<&str> {
        let nodes = result["nodes"].as_array().unwrap();
        nodes.iter().map(|n| n["label"].as_str().unwrap()).collect()
    }

    /// Both readers give the same graph for an ordinary file.
    #[test]
    fn the_text_reader_agrees_with_the_parse_tree() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shop.blood");
        let text = "#!/usr/bin/env blood\nnamespace shop.cart\n\n/// {\npub struct Cart { items: Vec<Item> }\n\
            struct Item { name: str }\nenum State { Open, Paid(u64) }\ntrait Priced { fn price(self) -> u64; }\n\
            impl Priced for Cart {\n    fn price(self) -> u64 { total(self) }\n}\n\
            fn total(cart: Cart) -> u64 { helper(cart.items.len()) }\nfn helper(n: u64) -> u64 { n }\n\
            const LIMIT: u64 = 3;\ntest \"adds {\" { assert(total(x) == 0) }\n";
        std::fs::write(&path, text).unwrap();
        let mut tree = extract_blood(&path);
        let mut read = extract_text(&path, text);
        // `assert` is a word of the grammar, so the parse tree has no call
        // there; the patterns take it for one, as upstream's do.
        let calls = read["raw_calls"].as_array_mut().unwrap();
        let before = calls.len();
        calls.retain(|call| call["callee"] != "assert");
        assert_eq!(before - calls.len(), 1);
        // Only the parse tree keeps a call's path; it reads calls in the
        // order of its walk, and tells a member from its receiver.
        for result in [&mut tree, &mut read] {
            let calls = result["raw_calls"].as_array_mut().unwrap();
            for call in calls.iter_mut() {
                call.as_object_mut().unwrap().shift_remove("blood_path");
            }
            calls.sort_by_key(Value::to_string);
        }
        assert_eq!(tree, read);
        assert!(labels(&tree).contains(&"test \"adds {\""));
    }

    /// Thousands of nested types and members are read without recursion.
    #[test]
    fn deep_nesting_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deep.blood");
        let text = format!(
            "Package {{ name: \"deep\" }}\n{}fn last() {{ }}{}\n",
            "trait A { ".repeat(1_000),
            "}".repeat(1_000)
        );
        std::fs::write(&path, &text).unwrap();
        assert!(labels(&extract_text(&path, &text)).contains(&".last()"));
        let text = format!("fn f() {{ a{}() }}\n", ".b".repeat(3_000));
        std::fs::write(&path, &text).unwrap();
        let result = extract_blood(&path);
        let calls = result["raw_calls"].as_array().unwrap();
        assert_eq!(calls[0]["blood_path"].as_array().unwrap().len(), 3_001);
    }

    /// Broken and cut-off files give a result from either reader.
    #[test]
    fn cut_off_files_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cut.blood");
        let text = "Package { name: \"é\", deps: [ { name: \"ü\" } ] }\nnamespace a.r#b\nimpl<T: Fn() -> U> P<T> for Q { fn r#x(é: 'ß') -> é = y.z ( 1 ) ; }\n\
            layer L<A> : S { fn m(a: B) needs { C } { @inline() r#type(); if (x) { } } }\nprop \"p\\\"q\" { \"\"\"a { b\"\"\" }\nfn a.B.c<T>();\nenum E { A(b, c), r#D { x: F }, }\n";
        for end in (0..=text.len()).filter(|end| text.is_char_boundary(*end)) {
            std::fs::write(&path, &text[..end]).unwrap();
            for result in [extract_blood(&path), extract_text(&path, &text[..end])] {
                assert!(!result["nodes"].as_array().unwrap().is_empty(), "{end}");
            }
            for start in (0..end.min(64)).filter(|start| text.is_char_boundary(*start)) {
                extract_text(&path, &text[start..end]);
            }
        }
    }
}
