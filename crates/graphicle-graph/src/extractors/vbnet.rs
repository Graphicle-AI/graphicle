// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/vbnet.py
//! Port of graphify/extractors/vbnet.py (Graphify 0.9.69, #3717): namespaces,
//! classes/modules/interfaces/structures/enums, members, `Handles` clauses and
//! arity-checked calls. VB identifiers are case-insensitive, so keys casefold.
//! Calls whose callee another file declares (a partial type's other part,
//! a base, a Module member, a typed local's type, a C# type) resolve
//! through [`resolve_vbnet_calls`] (Graphify 0.9.126, #4573).
use super::base::{file_stem, make_id, read_text};
use crate::{
    dedup_strings::casefold,
    extract::per_file::PerFile,
    fsutil, io_compat, path_syntax, python_compat,
    resolver_registry::{Rec, append_edges, at, edge_record},
};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};
use tree_sitter::Node;

fn type_kind(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "class_block" => "class",
        "module_block" => "module",
        "interface_block" => "interface",
        "structure_block" => "structure",
        "enum_block" => "enum",
        _ => return None,
    })
}
fn named(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}
type Body<'t> = (Node<'t>, String, String, String, String, Vec<String>);
struct Extractor<'t, 's> {
    source: &'s [u8],
    path: String,
    stem: String,
    nodes: Vec<Value>,
    edges: Vec<Value>,
    raw_calls: Vec<Value>,
    seen: HashSet<String>,
    seen_edges: HashSet<(String, String, String)>,
    types_by_name: HashMap<String, String>,
    /// Unique short names are a fallback only after namespace lookup.
    owner_by_short: HashMap<String, Option<String>>,
    owners: HashSet<String>,
    methods: HashMap<(String, String, usize), Vec<String>>,
    events: HashMap<(String, String), String>,
    /// (body, method id, owner key, type name, namespace, nested type names).
    bodies: Vec<Body<'t>>,
    pending_handles: Vec<(String, String, String, Node<'t>)>,
}
impl<'t> Extractor<'t, '_> {
    fn text(&self, node: Node<'_>) -> String {
        read_text(node, self.source)
    }
    fn qualified_owner(&self, receiver: &str, caller: &str) -> Option<String> {
        if let Some(global) = receiver.strip_prefix("global.") {
            return self.owners.get(global).cloned();
        }
        // A relative type name first searches the caller's namespace and its
        // parents; an explicit qualifier must never collapse to its last token.
        let mut scope = caller;
        while let Some((parent, _)) = scope.rsplit_once('.') {
            let candidate = format!("{parent}.{receiver}");
            if self.owners.contains(&candidate) {
                return Some(candidate);
            }
            scope = parent;
        }
        if let Some(owner) = self.owners.get(receiver) {
            return Some(owner.clone());
        }
        if receiver.contains('.') {
            return None;
        }
        self.owner_by_short.get(receiver).cloned().flatten()
    }
    #[allow(clippy::too_many_arguments)]
    fn add_node(
        &mut self,
        id: &str,
        label: &str,
        node: Node<'_>,
        kind: &str,
        source_backed: bool,
        callable: bool,
        metadata: &[(&str, Value)],
    ) -> String {
        if self.seen.insert(id.into()) {
            let mut details = Map::new();
            details.insert("language".into(), json!("vbnet"));
            details.insert("kind".into(), json!(kind));
            for (key, value) in metadata {
                details.insert((*key).into(), value.clone());
            }
            let mut item = Map::new();
            item.insert("id".into(), json!(id));
            item.insert("label".into(), json!(label));
            item.insert("file_type".into(), json!("code"));
            // A stub for an external namespace or type is sourceless: empty
            // file and location (Graphify 0.9.96, #4725).
            item.insert(
                "source_file".into(),
                json!(if source_backed {
                    self.path.as_str()
                } else {
                    ""
                }),
            );
            item.insert(
                "source_location".into(),
                json!(if source_backed {
                    format!("L{}", node.start_position().row + 1)
                } else {
                    String::new()
                }),
            );
            item.insert("metadata".into(), Value::Object(details));
            if callable {
                item.insert("_callable".into(), json!(true));
            }
            self.nodes.push(Value::Object(item));
        }
        id.into()
    }
    fn add_edge(&mut self, source: &str, target: &str, relation: &str, node: Node<'_>) {
        if source.is_empty()
            || target.is_empty()
            || source == target
            || !self
                .seen_edges
                .insert((source.into(), target.into(), relation.into()))
        {
            return;
        }
        self.edges.push(json!({"source":source,"target":target,"relation":relation,"confidence":"EXTRACTED","source_file":self.path,"source_location":format!("L{}",node.start_position().row+1),"weight":1.0}));
    }
    fn type_reference(&mut self, name: &str, node: Node<'_>) -> String {
        let short = name.rsplit('.').next().unwrap_or("").to_string();
        if let Some(target) = self.types_by_name.get(&casefold(&short)) {
            return target.clone();
        }
        self.add_node(
            &make_id(["vbnet", "type", casefold(name).as_str()]),
            &short,
            node,
            "external_type",
            false,
            false,
            &[],
        )
    }
    fn add_data_member(
        &mut self,
        type_id: &str,
        member: Node<'_>,
        name: &str,
        kind: &str,
        relation: &str,
    ) -> String {
        let id = self.add_node(
            &make_id([
                type_id,
                kind,
                casefold(name).as_str(),
                member.start_position().row.to_string().as_str(),
            ]),
            name,
            member,
            kind,
            true,
            false,
            &[],
        );
        self.add_edge(type_id, &id, relation, member);
        id
    }
    fn process_type(&mut self, block: Node<'t>, parent: &str, namespace: &str) {
        let kind = type_kind(block.kind()).unwrap_or_default();
        let Some(name_node) = block.child_by_field_name("name") else {
            return;
        };
        let name = self.text(name_node);
        let full_name = if namespace.is_empty() {
            name.clone()
        } else {
            format!("{namespace}.{name}")
        };
        let owner = casefold(&full_name);
        let stem = self.stem.clone();
        let type_id = self.add_node(
            &make_id([stem.as_str(), "type", owner.as_str()]),
            &name,
            block,
            kind,
            true,
            matches!(kind, "class" | "structure"),
            &[("name", json!(name)), ("full_name", json!(full_name))],
        );
        self.add_edge(parent, &type_id, "contains", block);
        self.types_by_name.insert(casefold(&name), type_id.clone());
        self.owner_by_short
            .entry(casefold(&name))
            .and_modify(|known| {
                if known.as_deref() != Some(owner.as_str()) {
                    *known = None;
                }
            })
            .or_insert_with(|| Some(owner.clone()));
        self.owners.insert(owner.clone());
        for clause in named(block) {
            let relation = match clause.kind() {
                "inherits_clause" => "inherits",
                "implements_clause" => "implements",
                _ => continue,
            };
            for type_node in named(clause).into_iter().filter(|c| c.kind() == "type") {
                let referenced = self.text(type_node);
                let target = self.type_reference(&referenced, type_node);
                self.add_edge(&type_id, &target, relation, clause);
            }
        }
        // Nested type names, for the cross-file resolver: a receiver named
        // like one is a nested type, not a corpus type (Graphify 0.9.126).
        let mut nested_types = vec![];
        for child in named(block) {
            let inner = if child.kind() == "type_declaration" {
                named(child).into_iter().next().unwrap_or(child)
            } else {
                child
            };
            if type_kind(inner.kind()).is_some()
                && let Some(inner_name) = inner.child_by_field_name("name")
            {
                nested_types.push(casefold(&self.text(inner_name)));
            }
        }
        for member in named(block) {
            match member.kind() {
                "enum_member" => {
                    if let Some(member_name) = member.child_by_field_name("name") {
                        let member_name = self.text(member_name);
                        // An enum member is a discriminant case, not a contained
                        // declaration (Graphify 0.9.76, 67a96aa); `case_of` targets
                        // are also never what a `New X()` constructs.
                        self.add_data_member(
                            &type_id,
                            member,
                            &member_name,
                            "enum_member",
                            "case_of",
                        );
                    }
                    continue;
                }
                "field_declaration" => {
                    for declarator in named(member)
                        .into_iter()
                        .filter(|c| c.kind() == "variable_declarator")
                    {
                        if let Some(member_name) = declarator.child_by_field_name("name") {
                            let member_name = self.text(member_name);
                            self.add_data_member(
                                &type_id,
                                declarator,
                                &member_name,
                                "field",
                                "contains",
                            );
                        }
                    }
                    continue;
                }
                "property_declaration" | "event_declaration" => {
                    if let Some(member_name) = member.child_by_field_name("name") {
                        let data_name = self.text(member_name);
                        let event = member.kind() == "event_declaration";
                        let id = self.add_data_member(
                            &type_id,
                            member,
                            &data_name,
                            if event { "event" } else { "property" },
                            "contains",
                        );
                        if event {
                            self.events
                                .insert((owner.clone(), casefold(&data_name)), id);
                        }
                    }
                    continue;
                }
                // An operator is a method member (Graphify 0.9.97).
                "method_declaration" | "constructor_declaration" | "operator_declaration" => {}
                _ => continue,
            }
            let (method_name, method_kind) = if member.kind() == "constructor_declaration" {
                ("New".to_string(), "constructor")
            } else {
                let Some(name_node) = member.child_by_field_name("name") else {
                    continue;
                };
                let kind = if member.kind() == "operator_declaration" {
                    "operator"
                } else {
                    "method"
                };
                (self.text(name_node), kind)
            };
            let parameters = member
                .child_by_field_name("parameters")
                .map(|p| {
                    named(p)
                        .into_iter()
                        .filter(|c| c.kind() == "parameter")
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let arity = parameters.len();
            let required = parameters
                .iter()
                .filter(|p| p.child_by_field_name("default_value").is_none())
                .count();
            let accepted = (required..=arity).collect::<Vec<_>>();
            let method_id = self.add_node(
                &make_id([
                    type_id.as_str(),
                    method_kind,
                    casefold(&method_name).as_str(),
                    arity.to_string().as_str(),
                    member.start_position().row.to_string().as_str(),
                ]),
                &format!("{method_name}()"),
                member,
                method_kind,
                true,
                true,
                &[
                    ("owner", json!(owner)),
                    ("name", json!(method_name)),
                    ("arity", json!(arity)),
                    ("accepted_arities", json!(accepted)),
                ],
            );
            self.add_edge(&type_id, &method_id, "method", member);
            for accepted in &accepted {
                self.methods
                    .entry((owner.clone(), casefold(&method_name), *accepted))
                    .or_default()
                    .push(method_id.clone());
            }
            for clause in named(member)
                .into_iter()
                .filter(|c| c.kind() == "handles_clause")
            {
                for handled in named(clause)
                    .into_iter()
                    .filter(|c| c.kind() == "namespace_name")
                {
                    let written = self.text(handled);
                    self.pending_handles
                        .push((method_id.clone(), owner.clone(), written, handled));
                }
            }
            self.bodies.push((
                member,
                method_id,
                owner.clone(),
                name.clone(),
                namespace.to_string(),
                nested_types.clone(),
            ));
        }
    }
    fn scan(&mut self, node: Node<'t>, parent: &str, namespace: &str) {
        if node.kind() == "imports_statement" {
            return;
        }
        if node.kind() == "namespace_block" {
            let Some(name_node) = node.child_by_field_name("name") else {
                return;
            };
            let local = self.text(name_node);
            let full = if namespace.is_empty() {
                local.clone()
            } else {
                format!("{namespace}.{local}")
            };
            let stem = self.stem.clone();
            let id = self.add_node(
                &make_id([stem.as_str(), "namespace", casefold(&full).as_str()]),
                &local,
                node,
                "namespace",
                true,
                false,
                &[("full_name", json!(full))],
            );
            self.add_edge(parent, &id, "contains", node);
            for child in named(node) {
                if child.id() != name_node.id() {
                    self.scan(child, &id, &full);
                }
            }
            return;
        }
        if type_kind(node.kind()).is_some() {
            self.process_type(node, parent, namespace);
            // Nested type declarations are the only child containers that still
            // need recursion after this type's own members.
            for child in named(node) {
                if child.kind() == "type_declaration" {
                    self.scan(child, parent, namespace);
                }
            }
            return;
        }
        for child in named(node) {
            self.scan(child, parent, namespace);
        }
    }
}
/// `_NAME`: a dotted VB name.
const NAME_PATTERN: &str = r"[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*";
static NAME: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(&format!("^{NAME_PATTERN}$")).unwrap());
static IDENT: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"^[A-Za-z_]\w*$").unwrap());
static AS_NEW: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(&format!(
        r"(?is)^As\s+New\s+(?:Global\.)?({NAME_PATTERN})\s*(.*)$"
    ))
    .unwrap()
});
static AS_TYPE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(&format!(
        r"(?is)^As\s+(?:Global\.)?({NAME_PATTERN})\s*(.*)$"
    ))
    .unwrap()
});
static NEW: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(&format!(
        r"(?is)^New\s+(?:Global\.)?({NAME_PATTERN})\s*(.*)$"
    ))
    .unwrap()
});
static GENERIC: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)^\(\s*Of\b").unwrap());
/// `_declared_type` (Graphify 0.9.126, #4573): the type a local, parameter
/// or loop variable is declared with, as written. `As New T()`, `As T` and
/// (with no `As` clause) `= New T()` name a type; generics, arrays and
/// anything else give None, so no call through it is guessed.
fn declared_type(as_clause: Option<&str>, initializer: Option<&str>) -> Option<String> {
    if let Some(as_clause) = as_clause.filter(|c| !c.is_empty()) {
        let clause = as_clause.trim();
        if let Some(m) = AS_NEW.captures(clause) {
            return (!GENERIC.is_match(&m[2])).then(|| m[1].to_string());
        }
        let m = AS_TYPE.captures(clause)?;
        return m[2].trim().is_empty().then(|| m[1].to_string());
    }
    let initializer = initializer.filter(|i| !i.is_empty())?;
    let m = NEW.captures(initializer.trim())?;
    (!GENERIC.is_match(&m[2])).then(|| m[1].to_string())
}
/// The first named child of `node` of `kind`.
fn first<'t>(node: Node<'t>, kind: &str) -> Option<Node<'t>> {
    named(node).into_iter().find(|c| c.kind() == kind)
}
/// `method_locals`: names declared in a method (parameters, locals, loop
/// and catch variables), casefolded, each to its declared type as written,
/// or None when it has none or is declared twice (a rebinding poisons the
/// name, as in the C# table).
fn method_locals<'t>(body: Node<'t>, source: &[u8]) -> HashMap<String, Option<String>> {
    let mut table: HashMap<String, Option<String>> = HashMap::new();
    let mut declare =
        |identifier: Node<'t>, as_clause: Option<Node<'t>>, initializer: Option<Node<'t>>| {
            let key = casefold(&read_text(identifier, source));
            let declared = declared_type(
                as_clause.map(|n| read_text(n, source)).as_deref(),
                initializer.map(|n| read_text(n, source)).as_deref(),
            );
            let poisoned = table.contains_key(&key);
            table.insert(key, if poisoned { None } else { declared });
        };
    if let Some(parameters) = body.child_by_field_name("parameters") {
        for parameter in named(parameters) {
            if parameter.kind() == "parameter"
                && let Some(name) = first(parameter, "identifier")
            {
                declare(name, first(parameter, "as_clause"), None);
            }
        }
    }
    let mut pending = vec![body];
    while let Some(node) = pending.pop() {
        if node.id() != body.id()
            && matches!(
                node.kind(),
                "method_declaration" | "constructor_declaration" | "property_declaration"
            )
        {
            continue;
        }
        match node.kind() {
            "dim_statement" => {
                let initializer = first(node, "expression");
                let as_clause = first(node, "as_clause");
                for identifier in named(node).into_iter().filter(|c| c.kind() == "identifier") {
                    declare(identifier, as_clause, initializer);
                }
            }
            "for_each_statement" | "for_statement" | "using_statement" => {
                if let Some(identifier) = first(node, "identifier") {
                    declare(identifier, first(node, "as_clause"), None);
                }
            }
            "catch_block" => {
                if let Some(identifier) = first(node, "identifier") {
                    declare(identifier, None, None);
                }
            }
            _ => {}
        }
        pending.extend(named(node));
    }
    table
}
/// `_flatten_multiline_strings` (Graphify 0.9.114, #5320): VB 14 lets a
/// string cross line breaks, but the pinned grammar only reads single-line
/// strings; the text after the break is read as code and an unclosed `(`
/// loses the rest of the file. Each such literal becomes `""` and every line
/// break inside it ` _` plus the break, so the statement stays one logical
/// line and every later line keeps its number.
fn flatten_multiline_strings(source: &[u8]) -> Vec<u8> {
    let n = source.len();
    let mut out = Vec::with_capacity(n);
    let mut i = 0;
    let mut at_token_start = true;
    while i < n {
        let ch = source[i];
        // A comment (`'` or REM) runs to the end of the line.
        let rem = at_token_start
            && source
                .get(i..i + 3)
                .is_some_and(|w| w.eq_ignore_ascii_case(b"rem"))
            && (i + 3 == n || b" \t:\r\n".contains(&source[i + 3]));
        if ch == b'\'' || rem {
            let end = source[i..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(n, |p| i + p);
            out.extend_from_slice(&source[i..end]);
            i = end;
            continue;
        }
        if ch == b'"' || (ch == b'$' && source.get(i + 1) == Some(&b'"')) {
            let start = i;
            let interpolated = ch == b'$';
            let mut j = i + if interpolated { 2 } else { 1 };
            let mut depth = 0usize;
            while j < n {
                let c = source[j];
                if interpolated && c == b'{' {
                    depth += 1;
                } else if interpolated && c == b'}' && depth > 0 {
                    depth -= 1;
                } else if c == b'"' && depth == 0 {
                    if source.get(j + 1) == Some(&b'"') {
                        j += 2;
                        continue;
                    }
                    break;
                }
                j += 1;
            }
            if j >= n {
                // Unterminated: left to the parser.
                out.extend_from_slice(&source[start..]);
                break;
            }
            let literal = &source[start..=j];
            let breaks = literal.iter().filter(|&&b| b == b'\n').count();
            if breaks > 0 {
                out.extend_from_slice(b"\"\"");
                for _ in 0..breaks {
                    out.extend_from_slice(b" _\n");
                }
            } else {
                out.extend_from_slice(literal);
            }
            i = j + 1;
            at_token_start = false;
            continue;
        }
        out.push(ch);
        at_token_start = !(ch.is_ascii_alphanumeric() || ch == b'_' || ch >= 0x80);
        i += 1;
    }
    out
}
/// `_OPEN_STRING_LINE`: a line whose last `"` opens a string the line never
/// closes, with no `'` comment before it.
static OPEN_STRING_LINE: std::sync::LazyLock<regex::bytes::Regex> =
    std::sync::LazyLock::new(|| {
        regex::bytes::Regex::new(r#"(?m)^(?:[^'"\r\n]|"[^"\r\n]*")*"[^"\r\n]*\r?$"#).unwrap()
    });
pub fn extract_vbnet(path: &Path) -> Value {
    let source = match super::base::read_source_bytes(path, true) {
        Ok(source) => source,
        Err(error) => {
            return json!({"nodes":[],"edges":[],"error":format!("VB.NET grammar failed to load: {}", io_compat::read_error(&error, path))});
        }
    };
    let mut parser = tree_sitter::Parser::new();
    if let Err(error) = parser.set_language(&graphicle_tree_sitter_vb_dotnet::LANGUAGE.into()) {
        return json!({"nodes":[],"edges":[],"error":format!("VB.NET grammar failed to load: {error}")});
    }
    // Multi-line strings are flattened before the parse: the grammar's error
    // recovery on them is lossy and slow.
    let source = if OPEN_STRING_LINE.is_match(&source) {
        flatten_multiline_strings(&source).into()
    } else {
        source
    };
    let Some(tree) = crate::extractors::base::parse_within_depth(&mut parser, &source) else {
        return json!({"nodes":[],"edges":[],"error":"VB.NET grammar failed to load: parse cancelled"});
    };
    let root = tree.root_node();
    let path_text = fsutil::path_string(path);
    let file_id = make_id([path_text.as_str()]);
    let parts = path_syntax::posix_parts(&path_text);
    let file_name = path_syntax::posix_name(&parts).to_string();
    let mut x = Extractor {
        source: &source,
        path: path_text,
        stem: file_stem(path),
        nodes: vec![],
        edges: vec![],
        raw_calls: vec![],
        seen: HashSet::new(),
        seen_edges: HashSet::new(),
        types_by_name: HashMap::new(),
        owner_by_short: HashMap::new(),
        owners: HashSet::new(),
        methods: HashMap::new(),
        events: HashMap::new(),
        bodies: vec![],
        pending_handles: vec![],
    };
    x.add_node(&file_id, &file_name, root, "file", true, false, &[]);
    // Namespaces this file imports, for the cross-file resolver. An alias
    // import (`Imports G = System.Collections.Generic`) brings no namespace
    // into scope.
    let mut file_imports: Vec<String> = vec![];
    for statement in named(root)
        .into_iter()
        .filter(|n| n.kind() == "imports_statement")
    {
        let Some(namespace_node) = named(statement)
            .into_iter()
            .find(|c| c.kind() == "namespace_name")
        else {
            continue;
        };
        let namespace = x.text(namespace_node);
        if statement.child_by_field_name("alias").is_none() && !file_imports.contains(&namespace) {
            file_imports.push(namespace.clone());
        }
        let target = x.add_node(
            &make_id(["vbnet", "namespace", casefold(&namespace).as_str()]),
            &namespace,
            namespace_node,
            "external_namespace",
            false,
            false,
            &[],
        );
        x.add_edge(&file_id, &target, "imports", statement);
    }
    x.scan(root, &file_id, "");
    for (method, owner, written, handled) in std::mem::take(&mut x.pending_handles) {
        let event = written.rsplit('.').next().unwrap_or("");
        let target = match x.events.get(&(owner, casefold(event))) {
            Some(target) => target.clone(),
            None => x.add_node(
                &make_id(["vbnet", "event", casefold(&written).as_str()]),
                &written,
                handled,
                "external_event",
                false,
                false,
                &[],
            ),
        };
        x.add_edge(&method, &target, "handles", handled);
    }
    for (body, caller, owner, type_name, namespace, nested_types) in std::mem::take(&mut x.bodies) {
        let locals = method_locals(body, x.source);
        let mut stack = vec![body];
        while let Some(node) = stack.pop() {
            if node.id() != body.id()
                && matches!(
                    node.kind(),
                    "method_declaration"
                        | "constructor_declaration"
                        | "property_declaration"
                        | "operator_declaration"
                )
            {
                continue;
            }
            if node.kind() == "invocation"
                && let Some(target) = node.child_by_field_name("target")
            {
                let written = x.text(target);
                let parts = written.split('.').collect::<Vec<_>>();
                let receiver_text = parts[..parts.len() - 1].join(".");
                let receiver = casefold(&receiver_text);
                let callee = parts[parts.len() - 1].to_string();
                let first_segment = receiver.split('.').next().unwrap_or("").to_string();
                // `.Save()` inside a With block, and `handler(x)` where
                // `handler` is a local, call a value: neither names a method
                // to resolve (Graphify 0.9.126, #4573).
                let value_call = written.starts_with('.')
                    || (receiver.is_empty() && locals.contains_key(&casefold(&callee)));
                let is_local = locals.contains_key(&first_segment);
                let self_receiver = !value_call
                    && (receiver.is_empty()
                        || receiver == "me"
                        || receiver == "myclass"
                        || receiver == casefold(&type_name));
                // Self/unqualified calls target the caller's own type; a
                // qualified call (`Helpers.Log()`) targets the named
                // type/module declared in this file. Anything else is left to
                // the cross-file resolver (`resolve_vbnet_calls`).
                let target_owner = if value_call {
                    None
                } else if self_receiver {
                    Some(owner.clone())
                } else if !is_local {
                    x.qualified_owner(&receiver, &owner)
                } else {
                    None
                };
                let arity = node
                    .child_by_field_name("arguments")
                    .map_or(0, |a| a.named_child_count());
                if let Some(target_owner) = &target_owner
                    && let Some([target]) = x
                        .methods
                        .get(&(target_owner.clone(), casefold(&callee), arity))
                        .map(Vec::as_slice)
                {
                    let target = target.clone();
                    x.add_edge(&caller, &target, "calls", node);
                    let mut kids = named(node);
                    kids.reverse();
                    stack.extend(kids);
                    continue;
                }
                let resolvable = !value_call
                    && IDENT.is_match(&callee)
                    && (receiver_text.is_empty() || NAME.is_match(&receiver_text));
                let receiver_kind = if !resolvable {
                    "value"
                } else if receiver.is_empty() {
                    "none"
                } else if self_receiver {
                    "me"
                } else if receiver == "mybase" {
                    "mybase"
                } else if is_local {
                    if receiver == first_segment {
                        "local"
                    } else {
                        "value"
                    }
                } else if first_segment == "me" || first_segment == "mybase" {
                    "value"
                } else {
                    "name"
                };
                if receiver_kind != "value" {
                    let mut raw = json!({"caller_nid":caller,"callee":callee,"arity":arity,"owner":target_owner,"is_member_call":true,"language":"vbnet","source_file":x.path,"source_location":format!("L{}",node.start_position().row+1),"caller_owner":owner,"receiver":receiver_text,"receiver_kind":receiver_kind,"namespace":namespace,"imports":file_imports});
                    if receiver_kind == "local"
                        && let Some(Some(declared)) = locals.get(&receiver)
                    {
                        raw["receiver_type"] = json!(declared);
                    }
                    if !nested_types.is_empty() {
                        raw["nested_types"] = json!(nested_types);
                    }
                    x.raw_calls.push(raw);
                }
            }
            let mut kids = named(node);
            kids.reverse();
            stack.extend(kids);
        }
    }
    let edges = std::mem::take(&mut x.edges)
        .into_iter()
        .filter(|e| {
            x.seen.contains(e["source"].as_str().unwrap_or(""))
                && x.seen.contains(e["target"].as_str().unwrap_or(""))
        })
        .collect::<Vec<_>>();
    json!({"nodes":x.nodes,"edges":edges,"raw_calls":x.raw_calls})
}

/// `_VB_TYPE_KINDS`.
const VB_TYPE_KINDS: [&str; 3] = ["class", "module", "structure"];
/// `_INFERRED_SCORE`.
const INFERRED_SCORE: f64 = 0.85;
/// A type a VB call can reach: a VB type by owner key, a C# type by node id,
/// or a base outside the corpus.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum TypeRef {
    Ext,
    Vb(String),
    Cs(String),
}
/// `str(value or "")`.
fn text_or_empty(value: &Value) -> String {
    if crate::build::truthy(value) {
        python_compat::string(value)
    } else {
        String::new()
    }
}
fn base_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}
/// `_enclosing_namespaces`: `a.b.c` -> `a.b.c`, `a.b`, `a`.
fn enclosing_namespaces(namespace: &str) -> Vec<String> {
    if namespace.is_empty() {
        return vec![];
    }
    let parts = namespace.split('.').collect::<Vec<_>>();
    (1..=parts.len())
        .rev()
        .map(|i| parts[..i].join("."))
        .collect()
}
/// `_VbCallIndex` (Graphify 0.9.126, #4573): corpus-wide lookup tables for
/// VB call resolution. Types are keyed by owner (the namespace-qualified
/// name, casefolded), so the parts of a partial type share one entry.
/// Members come from node metadata (`owner`, `name`, `accepted_arities`)
/// and C# targets from their `method` edges, which is all an unchanged file
/// contributes on an incremental build.
/// (owner, name) -> (method id, accepted arities).
/// (target, confidence, score, context).
type Binding = (String, &'static str, f64, String);
type MemberTable = HashMap<(String, String), Vec<(String, Vec<i64>)>>;
struct VbCallIndex {
    kind: HashMap<String, String>,
    namespace: HashMap<String, String>,
    members: MemberTable,
    module_owners: HashMap<String, HashSet<String>>,
    data_members: HashMap<String, HashSet<String>>,
    bases: HashMap<String, std::collections::BTreeSet<TypeRef>>,
    cs_full: HashMap<String, Vec<String>>,
    /// C# type id -> (method id, casefolded name, name as written).
    cs_methods: HashMap<String, Vec<(String, String, String)>>,
    chain_external: std::cell::RefCell<HashMap<String, bool>>,
}
impl VbCallIndex {
    fn new<E: Rec>(nodes: &[Value], edges: &[E]) -> Self {
        let mut node_by_id: HashMap<&str, &Value> = HashMap::new();
        let mut owner_of: HashMap<String, String> = HashMap::new();
        let mut kind: HashMap<String, String> = HashMap::new();
        let mut namespace: HashMap<String, String> = HashMap::new();
        let mut members: MemberTable = HashMap::new();
        let mut module_owners: HashMap<String, HashSet<String>> = HashMap::new();
        let mut data_node_names: HashMap<String, String> = HashMap::new();
        let mut cs_candidates: Vec<(&str, &Value)> = vec![];
        let mut cs_candidate_ids: HashSet<&str> = HashSet::new();
        for node in nodes {
            let Some(nid) = node["id"].as_str() else {
                continue;
            };
            node_by_id.insert(nid, node);
            let metadata = &node["metadata"];
            let metadata_kind = metadata["kind"].as_str().unwrap_or("");
            if metadata.is_object() && metadata["language"] == "vbnet" {
                if VB_TYPE_KINDS.contains(&metadata_kind) || metadata_kind == "interface" {
                    let mut owner = text_or_empty(&metadata["full_name"]);
                    if owner.is_empty() {
                        owner = text_or_empty(&node["label"]);
                    }
                    let owner = casefold(&owner);
                    if !owner.is_empty() {
                        owner_of.insert(nid.into(), owner.clone());
                        if VB_TYPE_KINDS.contains(&metadata_kind) {
                            kind.insert(owner.clone(), metadata_kind.into());
                            let ns = owner.rsplit_once('.').map_or("", |(ns, _)| ns);
                            namespace.insert(owner.clone(), ns.into());
                        }
                    }
                } else if matches!(metadata_kind, "method" | "constructor") {
                    let accepted = match metadata["accepted_arities"].as_array() {
                        Some(list) => list.iter().filter_map(Value::as_i64).collect(),
                        None => metadata["arity"].as_i64().into_iter().collect::<Vec<_>>(),
                    };
                    if let (Some(owner), Some(name)) =
                        (metadata["owner"].as_str(), metadata["name"].as_str())
                    {
                        members
                            .entry((casefold(owner), casefold(name)))
                            .or_default()
                            .push((nid.into(), accepted));
                        if metadata_kind == "method" {
                            module_owners
                                .entry(casefold(name))
                                .or_default()
                                .insert(casefold(owner));
                        }
                    }
                } else if matches!(metadata_kind, "field" | "property" | "event") {
                    data_node_names.insert(nid.into(), casefold(&text_or_empty(&node["label"])));
                }
            } else if let Some(sf) = node["source_file"].as_str()
                && sf.to_lowercase().ends_with(".cs")
                && node["file_type"] == "code"
                && node["type"] != "namespace"
            {
                let label = text_or_empty(&node["label"]);
                if IDENT.is_match(&label) && label != base_name(sf) && cs_candidate_ids.insert(nid)
                {
                    cs_candidates.push((nid, node));
                }
            }
        }
        // A Module's members are reachable unqualified only when the owner
        // really is a Module.
        for owners in module_owners.values_mut() {
            owners.retain(|o| kind.get(o).is_some_and(|k| k == "module"));
        }
        let mut cs_top_level: HashSet<String> = HashSet::new();
        let mut cs_methods: HashMap<String, Vec<(String, String, String)>> = HashMap::new();
        let mut data_members: HashMap<String, HashSet<String>> = HashMap::new();
        let mut bases: HashMap<String, std::collections::BTreeSet<TypeRef>> = HashMap::new();
        static WORD_START_RE: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"^\w+").unwrap());
        let word = &*WORD_START_RE;
        for edge in edges {
            let relation = at(edge, "relation").as_str().unwrap_or("");
            let source = at(edge, "source").as_str().unwrap_or("");
            let target = at(edge, "target").as_str().unwrap_or("");
            if relation == "contains" && cs_candidate_ids.contains(target) {
                let holder = node_by_id.get(source).copied().unwrap_or(&Value::Null);
                let holder_file = text_or_empty(&holder["source_file"]);
                // A C# type is declared in a file or a namespace; a property
                // or a nested member is contained by a type.
                if holder["type"] == "namespace"
                    || (!holder_file.is_empty() && holder["label"] == base_name(&holder_file))
                {
                    cs_top_level.insert(target.into());
                }
            }
            if relation == "method" && cs_candidate_ids.contains(source) {
                let label = node_by_id
                    .get(target)
                    .map(|n| text_or_empty(&n["label"]))
                    .unwrap_or_default();
                if let Some(name) = word.find(label.trim_start_matches('.')) {
                    cs_methods.entry(source.into()).or_default().push((
                        target.into(),
                        casefold(name.as_str()),
                        name.as_str().into(),
                    ));
                }
            } else if relation == "contains"
                && let (Some(owner), Some(name)) =
                    (owner_of.get(source), data_node_names.get(target))
            {
                data_members
                    .entry(owner.clone())
                    .or_default()
                    .insert(name.clone());
            } else if relation == "inherits"
                && let Some(owner) = owner_of.get(source)
            {
                let base = node_by_id.get(target);
                let entry = if base.is_none_or(|b| !crate::build::truthy(&b["source_file"])) {
                    TypeRef::Ext
                } else if let Some(vb) = owner_of.get(target) {
                    TypeRef::Vb(vb.clone())
                } else {
                    TypeRef::Cs(target.into())
                };
                bases.entry(owner.clone()).or_default().insert(entry);
            }
        }
        let mut cs_full: HashMap<String, Vec<String>> = HashMap::new();
        for (nid, node) in cs_candidates {
            if !cs_top_level.contains(nid) {
                continue;
            }
            let ns = casefold(&text_or_empty(&node["metadata"]["namespace"]));
            let label = casefold(&text_or_empty(&node["label"]));
            let full = if ns.is_empty() {
                label
            } else {
                format!("{ns}.{label}")
            };
            cs_full.entry(full).or_default().push(nid.into());
        }
        Self {
            kind,
            namespace,
            members,
            module_owners,
            data_members,
            bases,
            cs_full,
            cs_methods,
            chain_external: Default::default(),
        }
    }
    fn in_scope(namespace: &str, caller_namespace: &str, imports: &[String]) -> bool {
        namespace.is_empty()
            || namespace == caller_namespace
            || caller_namespace.starts_with(&format!("{namespace}."))
            || imports.iter().any(|i| i == namespace)
    }
    /// The types a written name can mean from this namespace, de-duplicated.
    fn find_types(
        &self,
        written: &str,
        caller_namespace: &str,
        imports: &[String],
    ) -> Vec<TypeRef> {
        let mut name = casefold(written);
        let prefixes = if let Some(rest) = name.strip_prefix("global.") {
            name = rest.to_string();
            vec![String::new()]
        } else {
            let mut prefixes = vec![String::new()];
            prefixes.extend(enclosing_namespaces(caller_namespace));
            prefixes.extend(imports.iter().cloned());
            prefixes
        };
        let mut found: Vec<TypeRef> = vec![];
        for prefix in prefixes {
            let full = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}.{name}")
            };
            if self
                .kind
                .get(&full)
                .is_some_and(|k| VB_TYPE_KINDS.contains(&k.as_str()))
            {
                let entry = TypeRef::Vb(full.clone());
                if !found.contains(&entry) {
                    found.push(entry);
                }
            }
            for nid in self.cs_full.get(&full).into_iter().flatten() {
                let entry = TypeRef::Cs(nid.clone());
                if !found.contains(&entry) {
                    found.push(entry);
                }
            }
        }
        found
    }
    /// True when the type's base chain ends in a base outside the corpus.
    fn chain_external(&self, owner: &str) -> bool {
        if let Some(known) = self.chain_external.borrow().get(owner) {
            return *known;
        }
        let mut seen = HashSet::new();
        let mut stack = vec![owner.to_string()];
        let mut external = false;
        while let Some(current) = stack.pop() {
            if !seen.insert(current.clone()) {
                continue;
            }
            for base in self.bases.get(&current).into_iter().flatten() {
                match base {
                    TypeRef::Ext => external = true,
                    TypeRef::Vb(vb) => stack.push(vb.clone()),
                    TypeRef::Cs(_) => {}
                }
            }
        }
        self.chain_external
            .borrow_mut()
            .insert(owner.to_string(), external);
        external
    }
    /// True when the type or a VB base declares a field, property or event
    /// called `name`.
    fn hidden_by_member(&self, owner: &str, name: &str) -> bool {
        let mut seen = HashSet::new();
        let mut stack = vec![owner.to_string()];
        while let Some(current) = stack.pop() {
            if !seen.insert(current.clone()) {
                continue;
            }
            if self
                .data_members
                .get(&current)
                .is_some_and(|names| names.contains(name))
            {
                return true;
            }
            for base in self.bases.get(&current).into_iter().flatten() {
                if let TypeRef::Vb(vb) = base {
                    stack.push(vb.clone());
                }
            }
        }
        false
    }
    /// Methods called `name` on one type; a C# target carries no arity.
    fn named(&self, at: &TypeRef, name: &str) -> Vec<(String, Option<Vec<i64>>)> {
        match at {
            TypeRef::Vb(owner) => self
                .members
                .get(&(owner.clone(), name.to_string()))
                .into_iter()
                .flatten()
                .map(|(nid, accepted)| (nid.clone(), Some(accepted.clone())))
                .collect(),
            TypeRef::Cs(nid) => self
                .cs_methods
                .get(nid)
                .into_iter()
                .flatten()
                .filter(|(_, folded, _)| folded == name)
                .map(|(target, _, _)| (target.clone(), None))
                .collect(),
            TypeRef::Ext => vec![],
        }
    }
    /// `lookup_member`: (target, found, depth) for the method `name` on the
    /// type or its nearest base. The nearest type that declares the name
    /// decides, at any arity (VB hides a base's or a Module's member by
    /// name). A VB target must accept the arity; a C# target has no arity
    /// here, so it must be the only method of that name.
    fn lookup_member(
        &self,
        start: &TypeRef,
        name: &str,
        arity: i64,
    ) -> (Option<String>, bool, usize) {
        let mut level = vec![start.clone()];
        let mut seen = HashSet::new();
        let mut depth = 0;
        while !level.is_empty() {
            let mut found = vec![];
            let mut following = vec![];
            for at in level {
                if !seen.insert(at.clone()) {
                    continue;
                }
                found.extend(self.named(&at, name));
                if let TypeRef::Vb(owner) = &at {
                    following.extend(
                        self.bases
                            .get(owner)
                            .into_iter()
                            .flatten()
                            .filter(|b| **b != TypeRef::Ext)
                            .cloned(),
                    );
                }
            }
            if !found.is_empty() {
                let matches: Vec<String> = if found.iter().any(|(_, accepted)| accepted.is_none()) {
                    if found.len() == 1 {
                        vec![found[0].0.clone()]
                    } else {
                        vec![]
                    }
                } else {
                    found
                        .iter()
                        .filter(|(_, accepted)| {
                            accepted.as_ref().is_some_and(|a| a.contains(&arity))
                        })
                        .map(|(nid, _)| nid.clone())
                        .collect()
                };
                let target = if matches.len() == 1 {
                    matches.into_iter().next()
                } else {
                    None
                };
                return (target, true, depth);
            }
            level = following;
            depth += 1;
        }
        (None, false, depth)
    }
    /// `_edge`: a binding whose caller's base chain leaves the corpus (a
    /// Form, a Page...) may be hidden by that base, so it is INFERRED.
    fn edge(target: Option<String>, external: bool, context: &str) -> Option<Binding> {
        let target = target?;
        Some(if external {
            (
                target,
                "INFERRED",
                INFERRED_SCORE,
                "external_base_may_hide".into(),
            )
        } else {
            (target, "EXTRACTED", 1.0, context.into())
        })
    }
    /// `resolve`: (target, confidence, score, context) for a raw call.
    fn resolve<R: Rec>(&self, call: &R) -> Option<Binding> {
        let get = |key: &str| call.rec_get(key).unwrap_or(&Value::Null);
        let name = casefold(&text_or_empty(get("callee")));
        let arity = get("arity").as_i64().unwrap_or(-1);
        let owner = casefold(&text_or_empty(get("caller_owner")));
        let namespace = casefold(&text_or_empty(get("namespace")));
        let imports = get("imports")
            .as_array()
            .into_iter()
            .flatten()
            .map(|i| casefold(&python_compat::string(i)))
            .collect::<Vec<_>>();
        let kind = get("receiver_kind").as_str().unwrap_or("");
        let external = self.chain_external(&owner);
        match kind {
            "none" | "me" => {
                let (target, found, depth) =
                    self.lookup_member(&TypeRef::Vb(owner.clone()), &name, arity);
                if found {
                    let context = if depth == 0 {
                        "partial_type_call"
                    } else {
                        "call"
                    };
                    return target.map(|t| (t, "EXTRACTED", 1.0, context.into()));
                }
                if kind == "me" {
                    return None;
                }
                // A field, property or event of that name is what `Name(...)`
                // means (a delegate field is invoked); it hides the Module's
                // Sub like a method does.
                if self.hidden_by_member(&owner, &name) {
                    return None;
                }
                let modules = self
                    .module_owners
                    .get(&name)
                    .into_iter()
                    .flatten()
                    .filter(|m| {
                        Self::in_scope(
                            self.namespace.get(*m).map_or("", String::as_str),
                            &namespace,
                            &imports,
                        )
                    })
                    .collect::<Vec<_>>();
                let [module] = modules.as_slice() else {
                    return None;
                };
                let (target, _, _) =
                    self.lookup_member(&TypeRef::Vb((*module).clone()), &name, arity);
                Self::edge(target, external, "call")
            }
            "mybase" => {
                let bases = self
                    .bases
                    .get(&owner)
                    .into_iter()
                    .flatten()
                    .filter(|b| **b != TypeRef::Ext)
                    .collect::<Vec<_>>();
                let [base] = bases.as_slice() else {
                    return None;
                };
                let (target, _, _) = self.lookup_member(base, &name, arity);
                target.map(|t| (t, "EXTRACTED", 1.0, "call".into()))
            }
            "local" => {
                let declared = text_or_empty(get("receiver_type"));
                if declared.is_empty() {
                    return None;
                }
                let types = self.find_types(&declared, &namespace, &imports);
                let [found] = types.as_slice() else {
                    return None;
                };
                let (target, _, _) = self.lookup_member(found, &name, arity);
                target.map(|t| (t, "INFERRED", INFERRED_SCORE, "call".into()))
            }
            "name" => {
                let receiver = text_or_empty(get("receiver"));
                let first = casefold(receiver.split('.').next().unwrap_or(""));
                if get("nested_types")
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|n| casefold(&python_compat::string(n)) == first)
                {
                    return None;
                }
                if self.hidden_by_member(&owner, &first) {
                    return None;
                }
                let types = self.find_types(&receiver, &namespace, &imports);
                let [found] = types.as_slice() else {
                    return None;
                };
                let (target, _, _) = self.lookup_member(found, &name, arity);
                let target = target?;
                let exact = match found {
                    TypeRef::Vb(_) => true,
                    TypeRef::Cs(nid) => {
                        let callee = get("callee");
                        self.cs_methods.get(nid).into_iter().flatten().any(
                            |(method, _, written)| {
                                *method == target && callee.as_str() == Some(written.as_str())
                            },
                        )
                    }
                    TypeRef::Ext => false,
                };
                if !exact {
                    return Some((target, "INFERRED", INFERRED_SCORE, "call".into()));
                }
                Self::edge(Some(target), external, "call")
            }
            _ => None,
        }
    }
}
/// `resolve_vbnet_calls` (Graphify 0.9.126, #4573): VB calls whose callee
/// is declared in another file. Covers a partial type's other parts, a base
/// class, a Module member called unqualified or by name, a typed local's
/// methods, and a C# type's methods. VB scoping (the caller's own type and
/// bases hide a Module's member, two in-scope Modules are ambiguous, a
/// Module is in scope only through its namespace) is not a name match, so
/// the shared name pass never sees these calls. Only a unique target makes
/// an edge, marked `_vbnet_resolved` so the build's cross-language filter
/// keeps it.
pub fn resolve_vbnet_calls(per: &[Value], nodes: &[Value], edges: &mut Vec<Value>) {
    resolve_vbnet_calls_any(per, nodes, edges);
}
/// The name the resolver registry knows it by.
pub fn resolve_vbnet_partial_calls(per: &[Value], nodes: &[Value], edges: &mut Vec<Value>) {
    resolve_vbnet_calls_any(per, nodes, edges);
}
/// [`resolve_vbnet_calls`] under the registry's name, edges in either form.
pub fn resolve_vbnet_partial_calls_any<P: PerFile, E: Rec>(
    per: &[P],
    nodes: &[Value],
    edges: &mut Vec<E>,
) {
    resolve_vbnet_calls_any(per, nodes, edges);
}
/// [`resolve_vbnet_calls`] over the per-file results and the edges in
/// either form. New edges are appended after the loop, which reads none of
/// them.
pub fn resolve_vbnet_calls_any<P: PerFile, E: Rec>(per: &[P], nodes: &[Value], edges: &mut Vec<E>) {
    let index = VbCallIndex::new(nodes, edges.as_slice());
    let mut existing = edges
        .iter()
        .filter(|e| at(*e, "relation") == "calls")
        .map(|e| (at(e, "source").clone(), at(e, "target").clone()))
        .collect::<HashSet<_>>();
    let mut added: Vec<E> = vec![];
    for call in per.iter().flat_map(|r| r.raw_calls().into_iter().flatten()) {
        if at(call, "language") != "vbnet" || !crate::build::truthy(at(call, "receiver_kind")) {
            continue;
        }
        let Some((target, confidence, score, context)) = index.resolve(call) else {
            continue;
        };
        let caller = at(call, "caller_nid").clone();
        let target = json!(target);
        if target == caller || !existing.insert((caller.clone(), target.clone())) {
            continue;
        }
        added.push(edge_record(json!({"source":caller,"target":target,"relation":"calls","context":context,"confidence":confidence,"confidence_score":score,"source_file":call.rec_get("source_file").cloned().unwrap_or(json!("")),"source_location":at(call, "source_location"),"weight":1.0,"_vbnet_resolved":true})));
    }
    append_edges(edges, added);
}
