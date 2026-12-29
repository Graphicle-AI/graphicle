// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/pascal.py
//! Pascal/Delphi AST traversal and the original regex fallback.
use super::{
    base::{file_stem, make_id, read_text},
    pascal_paths,
};
use crate::{Result, fsutil, io_compat, regex_compat};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::Path,
    sync::LazyLock,
};
use tree_sitter::Node;
macro_rules! pattern {
    ($name:ident,$text:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| regex_compat::compile($text));
    };
}
// The first alternative is a Delphi 12 multiline string (Graphify 0.9.133,
// #6257).
pattern!(
    TOKEN,
    r"(?s)'''[^\S\n]*\n.*?\n[^\S\n]*'''|'(?:''|[^'\n])*'|\{[^}]*\}|\(\*.*?\*\)|//[^\n]*"
);
pattern!(
    MODULE,
    r"(?i)\b(unit|program|library)\s+([A-Za-z_][\w.]*)\s*;"
);
pattern!(USES, r"(?is)\buses\b\s*([^;]+);");
macro_rules! type_header {
    () => {
        r"\b(?P<name>[A-Za-z_]\w*)(?:\s*<[^>]+>)?\s*=\s*(?:packed\s+)?(?P<kind>class|interface|record)\b(?:\s+(?:abstract|sealed)\b)?(?:\s*\(\s*(?P<bases>[^)]*)\s*\))?"
    };
}
macro_rules! method_declaration {
    () => {
        r"\b(?:procedure|function|constructor|destructor|operator)\s+(?P<method>[A-Za-z_]\w*)(?:\s*\([^)]*\))?(?:\s*:\s*[\w<>,\s.]+)?\s*;"
    };
}
pattern!(TYPE, concat!("(?i)", type_header!()));
// What follows the header of a type without a body: `;`, or `of TBase;`
// after `class` (Graphify 0.9.133, #6257).
pattern!(
    NO_TYPE_BODY,
    r"(?i)^\s*(?P<class_of>of\s+[A-Za-z_][\w.]*(?:\s*<[^>]+>)?\s*)?;"
);
// The tokens that nest, end or fill a type body. `&record` and `&end` are
// escaped names, which `type_body` skips.
pattern!(
    TYPE_BODY,
    concat!(
        "(?i)",
        type_header!(),
        r"|(?P<record>\brecord\b)|[:=]\s*(?:packed\s+)?object\b|(?P<end>\bend\b)|",
        method_declaration!()
    )
);
pattern!(END, r"(?i)\bend\s*;");
pattern!(
    IMPL,
    r"(?i)\b(?:procedure|function|constructor|destructor|operator)\s+(?P<qual>[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)?)(?:\s*<[^>]+>)?(?:\s*\([^)]*\))?(?:\s*:\s*[\w<>,\s.]+)?\s*;"
);
pattern!(BLOCK, r"(?i)\b(begin|end|case|try|asm|record)\b");
pattern!(BEGIN, r"(?i)\bbegin\b");
pattern!(CALL, r"\b([A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*)\s*[(;]");
pattern!(INTERFACE, r"(?i)\binterface\b");
pattern!(IMPLEMENTATION, r"(?i)\bimplementation\b");
pattern!(FINAL, r"(?i)\b(initialization|finalization)\b");
pattern!(IN, r"(?i)\s+in\s+");
pattern!(UNIT_NAME, r"^[A-Za-z_][\w.]*$");
pattern!(BASE_NAME, r"^[A-Za-z_]\w*$");
const KEYWORDS: &[&str] = &[
    "begin",
    "end",
    "if",
    "then",
    "else",
    "while",
    "do",
    "for",
    "to",
    "downto",
    "repeat",
    "until",
    "case",
    "of",
    "try",
    "finally",
    "except",
    "with",
    "inherited",
    "result",
    "var",
    "const",
    "type",
    "nil",
    "true",
    "false",
    "exit",
    "break",
    "continue",
    "uses",
    "unit",
    "program",
    "library",
    "interface",
    "implementation",
    "initialization",
    "finalization",
    "procedure",
    "function",
    "constructor",
    "destructor",
    "operator",
    "class",
    "record",
    "object",
    "array",
    "string",
    "integer",
    "boolean",
    "real",
    "char",
    "writeln",
    "write",
    "readln",
    "read",
    "assigned",
    "length",
    "high",
    "low",
    "inc",
    "dec",
    "new",
    "dispose",
    "setlength",
    "copy",
    "pos",
    "trim",
    "format",
    "inttostr",
    "strtoint",
    "ord",
    "chr",
    "sizeof",
    "create",
    "free",
    "destroy",
];
fn trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'))
}
/// Blanks comments and the contents of strings, keeping newlines and every
/// character's place. The quotes stay, so `uses Foo in 'Foo.pas'` still
/// splits on `in` (Graphify 0.9.133, #6257).
pub fn strip_comments(s: &str) -> String {
    let blank = |t: &str| -> String {
        t.chars()
            .map(|c| if c == '\n' { '\n' } else { ' ' })
            .collect()
    };
    TOKEN
        .replace_all(s, |c: &regex::Captures| {
            super::base::checkpoint();
            let t = &c[0];
            match t.strip_prefix('\'').and_then(|t| t.strip_suffix('\'')) {
                Some(inner) => format!("'{}'", blank(inner)),
                None => blank(t),
            }
        })
        .into_owned()
}
/// `_pascal_type_body` (Graphify 0.9.133, #6257): the end of the type body
/// that starts at `start`, nested types balanced, and the `(name, offset)` of
/// each method declared at its own depth.
fn type_body(text: &str, start: usize) -> (usize, Vec<(&str, usize)>) {
    let mut depth = 1;
    let mut methods = vec![];
    let mut pos = start;
    while pos < text.len()
        && let Some(token) = TYPE_BODY.captures_at(text, pos)
    {
        super::base::checkpoint();
        let whole = token.get(0).unwrap();
        let word = token.name("end").or_else(|| token.name("record"));
        if word.is_some() && text[..whole.start()].ends_with('&') {
            pos = whole.end();
            continue;
        }
        pos = whole.end();
        if token.name("end").is_some() {
            depth -= 1;
            if depth == 0 {
                return match END
                    .find_at(text, whole.start())
                    .filter(|end| end.start() == whole.start())
                {
                    Some(end) => (end.end(), methods),
                    None => (text.len(), vec![]),
                };
            }
        } else if let Some(method) = token.name("method") {
            if depth == 1 {
                methods.push((method.as_str(), whole.start()));
            }
        } else if !NO_TYPE_BODY.is_match(&text[pos..]) {
            depth += 1;
        }
    }
    (text.len(), vec![])
}
pub fn split_sections(s: &str) -> (&str, usize, &str, usize) {
    if let (Some(a), Some(b)) = (INTERFACE.find(s), IMPLEMENTATION.find(s)) {
        let end = FINAL
            .find(&s[b.end()..])
            .map_or(s.len(), |m| b.end() + m.start());
        let iface = if a.end() > b.start() {
            ""
        } else {
            &s[a.end()..b.start()]
        };
        (iface, a.end(), &s[b.end()..end], b.end())
    } else {
        ("", 0, s, 0)
    }
}
pub fn split_uses(s: &str) -> Vec<String> {
    s.split(',')
        .filter_map(|p| {
            let p = trim(p);
            let p = IN.find(p).map_or(p, |m| &p[..m.start()]);
            let p = trim(p).trim_matches(';');
            (!p.is_empty() && UNIT_NAME.is_match(p)).then(|| p.to_string())
        })
        .collect()
}
pub fn split_bases(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i64;
    let mut buf = String::new();
    for c in s.chars() {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            ',' if depth == 0 => {
                out.push(std::mem::take(&mut buf));
                continue;
            }
            _ => {}
        }
        buf.push(c);
    }
    out.push(buf);
    out.into_iter()
        .filter_map(|b| {
            let b = trim(&b);
            // Python's <.*$ is not DOTALL: a generic spanning a newline
            // must not turn into a valid base merely by truncating at '<'.
            let line_start = b.rfind('\n').map_or(0, |i| i + 1);
            let b = b[line_start..]
                .find('<')
                .map_or(b, |i| &b[..line_start + i]);
            BASE_NAME.is_match(b).then(|| b.to_string())
        })
        .collect()
}
pub fn find_body(s: &str, start: usize) -> (usize, usize) {
    let Some(m) = BEGIN.find_at(s, start.min(s.len())) else {
        return (0, 0);
    };
    let a = m.end();
    let mut depth = 1;
    for m in BLOCK.find_iter(&s[a..]) {
        let kw = m.as_str().to_lowercase();
        if kw == "end" {
            depth -= 1;
            if depth == 0 {
                return (a, a + m.start());
            }
        } else {
            depth += 1;
        }
    }
    (a, s.len())
}
#[derive(Default)]
pub struct CalleeResolver {
    bases: HashMap<String, Vec<String>>,
    classes: HashMap<String, HashMap<String, Vec<String>>>,
    module: HashMap<String, Vec<String>>,
    global: HashMap<String, Vec<String>>,
    owners: HashMap<String, String>,
}
impl CalleeResolver {
    pub fn new(records: &[(String, String, String)], edges: &[Value], module: &str) -> Self {
        let mut s = Self::default();
        for e in edges {
            if e["relation"] == "inherits"
                && let (Some(a), Some(b)) = (e["source"].as_str(), e["target"].as_str())
            {
                s.bases.entry(a.into()).or_default().push(b.into());
            }
        }
        for (id, container, name) in records {
            s.owners.insert(id.clone(), container.clone());
            s.global.entry(name.clone()).or_default().push(id.clone());
            if container == module {
                s.module.entry(name.clone()).or_default().push(id.clone());
            } else {
                s.classes
                    .entry(container.clone())
                    .or_default()
                    .entry(name.clone())
                    .or_default()
                    .push(id.clone());
            }
        }
        s
    }
    pub fn resolve(&self, caller: &str, name: &str) -> Option<String> {
        let one = |xs: &Vec<String>| {
            if xs.len() == 1 {
                Some(xs[0].clone())
            } else {
                None
            }
        };
        if let Some(owner) = self.owners.get(caller) {
            if let Some(xs) = self
                .classes
                .get(owner)
                .and_then(|m| m.get(name))
                .filter(|xs| !xs.is_empty())
            {
                return one(xs);
            }
            let mut queue = VecDeque::from(self.bases.get(owner).cloned().unwrap_or_default());
            let mut seen = HashSet::new();
            while let Some(base) = queue.pop_front() {
                if !seen.insert(base.clone()) {
                    continue;
                }
                if let Some(xs) = self
                    .classes
                    .get(&base)
                    .and_then(|m| m.get(name))
                    .filter(|xs| !xs.is_empty())
                {
                    return one(xs);
                }
                queue.extend(self.bases.get(&base).cloned().unwrap_or_default());
            }
        }
        if let Some(xs) = self.module.get(name).filter(|xs| !xs.is_empty()) {
            return one(xs);
        }
        self.global.get(name).and_then(one)
    }
}
struct Output {
    path: String,
    stem: String,
    file: String,
    module: String,
    nodes: Vec<Value>,
    edges: Vec<Value>,
    seen: HashSet<String>,
    edge_keys: HashSet<(String, String, String)>,
    call_pairs: HashSet<(String, String)>,
    raw: Vec<Value>,
    /// Unit-level `var` name to its type name, both lowercased, for the
    /// global-object call pass; `None` on the regex path (Graphify 0.9.112).
    globals: Option<serde_json::Map<String, Value>>,
}
impl Output {
    fn new(path: &Path) -> Self {
        let name = fsutil::path_string(path);
        let id = make_id([name.as_str()]);
        let mut out = Self {
            path: name,
            stem: file_stem(path),
            file: id.clone(),
            module: id.clone(),
            nodes: vec![],
            edges: vec![],
            seen: HashSet::new(),
            edge_keys: HashSet::new(),
            call_pairs: HashSet::new(),
            raw: vec![],
            globals: None,
        };
        out.node(
            &id,
            &path.file_name().unwrap_or_default().to_string_lossy(),
            1,
        );
        out
    }
    fn node(&mut self, id: &str, label: &str, line: usize) {
        if self.seen.insert(id.into()) {
            self.nodes.push(json!({"id":id,"label":label,"file_type":"code","source_file":self.path,"source_location":format!("L{line}")}));
        }
    }
    fn edge(&mut self, a: &str, b: &str, rel: &str, line: usize, context: Option<&str>) {
        if self.edge_keys.insert((a.into(), b.into(), rel.into())) {
            let mut e = json!({"source":a,"target":b,"relation":rel,"confidence":"EXTRACTED","source_file":self.path,"source_location":format!("L{line}"),"weight":1.0});
            if let Some(c) = context.filter(|v| !v.is_empty()) {
                e["context"] = json!(c);
            }
            self.edges.push(e);
        }
    }
    fn inherit(&mut self, class: &str, base: &str, line: usize) {
        let mut id = make_id([self.stem.as_str(), base]);
        if !self.seen.contains(&id) {
            if let Some(resolved) = pascal_paths::resolve_class(Path::new(&self.path), base) {
                id = resolved;
            } else {
                id = make_id([base]);
                self.node(&id, base, line);
            }
        }
        self.edge(class, &id, "inherits", line, None);
    }
    fn emit_call(&mut self, resolver: &CalleeResolver, caller: &str, name: &str, line: usize) {
        self.emit_qualified(resolver, caller, name, line, None);
    }
    /// A call, reported with the `Obj` of `Obj.Method` when it may name a
    /// global object (`qualifier` already filtered for shadowing).
    fn emit_qualified(
        &mut self,
        resolver: &CalleeResolver,
        caller: &str,
        name: &str,
        line: usize,
        qualifier: Option<&str>,
    ) {
        let target = resolver.resolve(caller, name);
        if target.as_deref() == Some(caller) {
            return;
        }
        let Some(target) = target else {
            self.raw_call(caller, name, line, qualifier);
            return;
        };
        if self.call_pairs.insert((caller.into(), target.clone())) {
            self.edge(caller, &target, "calls", line, Some("call"));
        }
    }
    fn raw_call(&mut self, caller: &str, name: &str, line: usize, qualifier: Option<&str>) {
        let mut raw = json!({"source_file":self.path,"source_location":format!("L{line}"),"caller_nid":caller,"callee":name});
        if let Some(qualifier) = qualifier {
            raw["qualifier"] = json!(qualifier);
        }
        self.raw.push(raw);
    }
    fn finish(self) -> Value {
        let mut out = json!({"nodes":self.nodes,"edges":self.edges,"input_tokens":0,"output_tokens":0,"raw_calls":self.raw});
        if let Some(globals) = self.globals {
            out["global_vars"] = Value::Object(globals);
        }
        out
    }
}
fn line(s: &str, byte: usize) -> usize {
    s[..byte].bytes().filter(|c| *c == b'\n').count() + 1
}
pub fn extract_regex(path: &Path) -> Value {
    let raw = match super::base::read_source_text(path, false) {
        Ok(s) => s,
        Err(e) => return json!({"nodes":[],"edges":[],"error":io_compat::read_error(&e,path)}),
    };
    let mut out = Output::new(path);
    let stripped = strip_comments(&raw);
    if let Some(m) = MODULE.captures(&stripped) {
        let name = &m[2];
        let id = make_id([out.stem.as_str(), name]);
        let n = line(&stripped, m.get(0).unwrap().start());
        out.node(&id, name, n);
        out.edge(&out.file.clone(), &id, "contains", n, None);
        out.module = id;
    }
    let (iface, iface_off, imp, imp_off) = split_sections(&stripped);
    for (text, off) in [(iface, iface_off), (imp, imp_off)] {
        for m in USES.captures_iter(text) {
            super::base::checkpoint();
            let n = line(&stripped, off + m.get(0).unwrap().start());
            for unit in split_uses(&m[1]) {
                let id = pascal_paths::resolve_unit(path, &unit);
                out.edge(&out.module.clone(), &id, "imports", n, Some("import"));
            }
        }
    }
    // Types of both sections. The spans of the implementation's own types are
    // kept, so a method declared inside one is not read as a routine below
    // (Graphify 0.9.133, #6257).
    let mut type_spans: Vec<(usize, usize)> = Vec::new();
    let mut pos = 0;
    while pos < stripped.len()
        && let Some(m) = TYPE.captures_at(&stripped, pos)
    {
        super::base::checkpoint();
        let whole = m.get(0).unwrap();
        let bodyless = NO_TYPE_BODY.captures(&stripped[whole.end()..]);
        let after = bodyless
            .as_ref()
            .map(|suffix| whole.end() + suffix.get(0).unwrap().end());
        if let Some(after) = after
            && bodyless.is_some_and(|suffix| suffix.name("class_of").is_some())
        {
            // `TBaseClass = class of TBase;` names a class reference.
            pos = after;
            continue;
        }
        let name = &m["name"];
        let n = line(&stripped, whole.start());
        let id = make_id([out.stem.as_str(), name]);
        out.node(&id, name, n);
        out.edge(&out.module.clone(), &id, "contains", n, None);
        for base in split_bases(m.name("bases").map_or("", |m| m.as_str())) {
            out.inherit(&id, &base, n);
        }
        if let Some(after) = after {
            // A one-line or forward declaration.
            pos = after;
            continue;
        }
        let (end, methods) = type_body(&stripped, whole.end());
        if whole.start() >= imp_off {
            type_spans.push((whole.start() - imp_off, end - imp_off));
        }
        for (name, at) in methods {
            let n = line(&stripped, at);
            let mid = make_id([id.as_str(), name]);
            out.node(&mid, &format!("{name}()"), n);
            out.edge(&id, &mid, "method", n, None);
        }
        pos = end;
    }
    let mut records = Vec::new();
    let mut bodies = Vec::new();
    for m in IMPL.captures_iter(imp) {
        super::base::checkpoint();
        let start = m.get(0).unwrap().start();
        if type_spans.iter().any(|&(a, b)| a <= start && start < b) {
            continue;
        }
        let qualified = &m["qual"];
        let n = line(&stripped, imp_off + m.get(0).unwrap().start());
        let (container, relation, label, name) =
            if let Some((class, method)) = qualified.split_once('.') {
                let class = make_id([out.stem.as_str(), class]);
                let owned = out.seen.contains(&class);
                (
                    if owned { class } else { out.module.clone() },
                    if owned { "method" } else { "contains" },
                    format!("{method}()"),
                    method.to_lowercase(),
                )
            } else {
                (
                    out.module.clone(),
                    "contains",
                    format!("{qualified}()"),
                    qualified.to_lowercase(),
                )
            };
        let id = make_id([out.stem.as_str(), qualified]);
        out.node(&id, &label, n);
        out.edge(&container, &id, relation, n, None);
        let (a, b) = find_body(imp, m.get(0).unwrap().end());
        records.push((id.clone(), container, name));
        bodies.push((id, n, if a == 0 { "" } else { &imp[a..b] }));
    }
    let resolver = CalleeResolver::new(&records, &out.edges, &out.module);
    for (caller, n, body) in bodies {
        for m in CALL.captures_iter(body) {
            let name = m[1].rsplit('.').next().unwrap().to_lowercase();
            if KEYWORDS.contains(&name.as_str()) {
                continue;
            }
            let n = n + line(body, m.get(0).unwrap().start()) - 1;
            out.emit_call(&resolver, &caller, &name, n);
        }
    }
    out.finish()
}
fn children(n: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    super::base::each_child(n)
}
fn proc_name(n: Node<'_>, source: &[u8]) -> Option<String> {
    n.child_by_field_name("name")
        .or_else(|| {
            children(n).find(|c| matches!(c.kind(), "identifier" | "genericDot" | "genericTpl"))
        })
        .map(|n| read_text(n, source))
}
struct Extractor<'a, 'tree> {
    source: &'a [u8],
    out: Output,
    bodies: Vec<(String, Node<'tree>, String, String)>,
    /// Class id to the field names it declares (lowercased).
    fields_of: HashMap<String, HashSet<String>>,
    /// Routine id to the names its parameters, locals and class fields
    /// declare: a qualifier of one of them is no global object.
    shadow: HashMap<String, HashSet<String>>,
}
/// The type of a `declVar` or `declField` when it is a plain typeref
/// (`Data.TDM` gives `TDM`); arrays, records and pointers give `None`.
fn plain_type_name(decl: Node<'_>, source: &[u8]) -> Option<String> {
    let ty = children(decl).find(|c| c.kind() == "type")?;
    let typeref = children(ty).find(|c| c.kind() == "typeref")?;
    children(typeref)
        .filter(|c| c.kind() == "identifier")
        .map(|c| read_text(c, source))
        .last()
}
fn declared_names<'a>(decl: Node<'a>, source: &'a [u8]) -> impl Iterator<Item = String> + 'a {
    children(decl)
        .filter(|c| c.kind() == "identifier")
        .map(move |c| read_text(c, source).to_lowercase())
}
/// `(qualifier, member)`, lowercased, for a plain `Ident.Ident` exprDot. A
/// chain (`Grid.Columns.Add`) nests another exprDot and gives `None`.
fn qualified_pair(node: Node<'_>, source: &[u8]) -> Option<(String, String)> {
    if node.kind() != "exprDot" {
        return None;
    }
    let parts = children(node)
        .filter(|c| c.is_named() && c.kind() != "kDot")
        .collect::<Vec<_>>();
    match parts.as_slice() {
        [a, b] if a.kind() == "identifier" && b.kind() == "identifier" => Some((
            read_text(*a, source).to_lowercase(),
            read_text(*b, source).to_lowercase(),
        )),
        _ => None,
    }
}
impl<'tree> Extractor<'_, 'tree> {
    fn walk(&mut self, node: Node<'tree>, parent: &str) {
        let n = node.start_position().row + 1;
        match node.kind() {
            "unit" | "program" | "library" => {
                let name = children(node)
                    .find(|c| c.kind() == "moduleName")
                    .map(|n| read_text(n, self.source))
                    .unwrap_or_else(|| {
                        Path::new(&self.out.path)
                            .file_stem()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned()
                    });
                let id = make_id([self.out.stem.as_str(), &name]);
                self.out.node(&id, &name, n);
                self.out
                    .edge(&self.out.file.clone(), &id, "contains", n, None);
                self.out.module = id.clone();
                for child in children(node) {
                    self.walk(child, &id);
                }
                return;
            }
            // Only a var block directly under the unit is global (Graphify
            // 0.9.112, #3101).
            "declVars" if parent == self.out.module => {
                for decl in children(node).filter(|c| c.kind() == "declVar") {
                    let Some(type_name) = plain_type_name(decl, self.source) else {
                        continue;
                    };
                    for name in declared_names(decl, self.source) {
                        self.out
                            .globals
                            .get_or_insert_default()
                            .insert(name, json!(type_name.to_lowercase()));
                    }
                }
                return;
            }
            "declUses" => {
                for child in children(node).filter(|c| c.kind() == "moduleName") {
                    let id = pascal_paths::resolve_unit(
                        Path::new(&self.out.path),
                        &read_text(child, self.source),
                    );
                    self.out.edge(parent, &id, "imports", n, Some("import"));
                }
                return;
            }
            "declType" => {
                let name = children(node)
                    .find(|c| c.kind() == "identifier")
                    .map(|n| read_text(n, self.source));
                // An enumerated type (`TColor = (clRed, clGreen);`) nests its
                // values under type -> declEnum -> declEnumValue; each value is a
                // `case_of` case (Graphify 0.9.76, b462631).
                let enumerated = children(node)
                    .filter(|c| c.kind() == "type")
                    .find_map(|c| children(c).find(|gc| gc.kind() == "declEnum"));
                if let (Some(name), Some(enumerated)) = (name.as_deref(), enumerated)
                    && !name.is_empty()
                {
                    let id = make_id([self.out.stem.as_str(), name]);
                    self.out.node(&id, name, n);
                    self.out.edge(parent, &id, "contains", n, None);
                    for value in children(enumerated).filter(|c| c.kind() == "declEnumValue") {
                        let Some(value_name) = children(value)
                            .find(|c| c.kind() == "identifier")
                            .map(|c| read_text(c, self.source))
                            .filter(|s| !s.is_empty())
                        else {
                            continue;
                        };
                        let value_line = value.start_position().row + 1;
                        let value_id = make_id([id.as_str(), &value_name]);
                        self.out.node(&value_id, &value_name, value_line);
                        self.out.edge(&id, &value_id, "case_of", value_line, None);
                    }
                    return;
                }
                let kind = children(node)
                    .find(|c| matches!(c.kind(), "declClass" | "declIntf" | "declHelper"));
                if let (Some(name), Some(kind)) = (name, kind)
                    && !name.is_empty()
                {
                    let id = make_id([self.out.stem.as_str(), &name]);
                    self.out.node(&id, &name, n);
                    self.out.edge(parent, &id, "contains", n, None);
                    // A form publishes its components as fields, so inside
                    // its methods `Query.Open` is the component.
                    let mut fields = HashSet::new();
                    let mut scopes = vec![kind];
                    while let Some(scope) = scopes.pop() {
                        for member in children(scope) {
                            match member.kind() {
                                "declField" => fields.extend(declared_names(member, self.source)),
                                "declSection" | "declVars" => scopes.push(member),
                                _ => {}
                            }
                        }
                    }
                    self.fields_of.insert(id.clone(), fields);
                    for child in children(kind).filter(|c| c.kind() == "typeref") {
                        self.out.inherit(&id, &read_text(child, self.source), n);
                    }
                    for child in children(kind) {
                        self.walk(child, &id);
                    }
                    return;
                }
            }
            "declProcFwd" => {
                if let Some(header) = children(node).find(|c| c.kind() == "declProc")
                    && let Some(name) =
                        proc_name(header, self.source).filter(|s| !s.is_empty() && !s.contains('.'))
                {
                    let id = make_id([parent, &name]);
                    self.out.node(&id, &format!("{name}()"), n);
                    self.out.edge(parent, &id, "method", n, None);
                }
                return;
            }
            "defProc" => {
                if let Some(header) = children(node).find(|c| c.kind() == "declProc")
                    && let Some(name) = proc_name(header, self.source).filter(|s| !s.is_empty())
                {
                    let mut container = parent.to_string();
                    let label = if let Some((class, method)) = name.split_once('.') {
                        let id = make_id([self.out.stem.as_str(), class]);
                        if self.out.seen.contains(&id) {
                            container = id;
                        }
                        format!("{method}()")
                    } else {
                        format!("{name}()")
                    };
                    let id = make_id([self.out.stem.as_str(), &name]);
                    self.out.node(&id, &label, n);
                    self.out.edge(
                        &container,
                        &id,
                        if container != parent {
                            "method"
                        } else {
                            "contains"
                        },
                        n,
                        None,
                    );
                    if let Some(body) = children(node).find(|c| c.kind() == "block") {
                        let mut shadowed =
                            self.fields_of.get(&container).cloned().unwrap_or_default();
                        for scope in [header, node] {
                            for member in children(scope) {
                                match member.kind() {
                                    "declArgs" => {
                                        for arg in
                                            children(member).filter(|c| c.kind() == "declArg")
                                        {
                                            shadowed.extend(declared_names(arg, self.source));
                                        }
                                    }
                                    "declVars" => {
                                        for decl in
                                            children(member).filter(|c| c.kind() == "declVar")
                                        {
                                            shadowed.extend(declared_names(decl, self.source));
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        self.shadow.insert(id.clone(), shadowed);
                        self.bodies.push((
                            id,
                            body,
                            container,
                            label.strip_suffix("()").unwrap_or(&label).to_lowercase(),
                        ));
                    }
                    return;
                }
            }
            _ => {}
        }
        for child in children(node) {
            self.walk(child, parent);
        }
    }
    /// The qualifier, kept only when it may name a global object: `Self` and
    /// names the routine declares itself are dropped.
    fn visible_qualifier(&self, caller: &str, qualifier: Option<String>) -> Option<String> {
        qualifier.filter(|q| {
            q != "self"
                && !self
                    .shadow
                    .get(caller)
                    .is_some_and(|names| names.contains(q))
        })
    }
    fn calls(&mut self, node: Node<'tree>, caller: &str, resolver: &CalleeResolver) {
        let n = node.start_position().row + 1;
        if node.kind() == "exprCall" {
            if let Some(child) = children(node).find(|c| c.is_named() && c.kind() != "exprArgs") {
                let (qualifier, name) = match qualified_pair(child, self.source) {
                    Some((q, m)) => (Some(q), m),
                    None => {
                        let text = read_text(child, self.source);
                        (None, text.rsplit('.').next().unwrap_or("").to_lowercase())
                    }
                };
                if !name.is_empty() {
                    let qualifier = self.visible_qualifier(caller, qualifier);
                    self.out
                        .emit_qualified(resolver, caller, &name, n, qualifier.as_deref());
                }
            }
        } else if node.kind() == "statement" {
            let named = children(node).filter(|n| n.is_named()).collect::<Vec<_>>();
            if named.len() == 1 && named[0].kind() == "identifier" {
                let text = read_text(named[0], self.source);
                self.out
                    .emit_call(resolver, caller, &text.to_lowercase(), n);
            } else if named.len() == 1
                && let Some((qualifier, name)) = qualified_pair(named[0], self.source)
                && let Some(qualifier) = self.visible_qualifier(caller, Some(qualifier))
            {
                // `DM.Open;`: a parameterless qualified call has no exprCall
                // wrapper; it is reported for the global-object pass rather
                // than resolved by bare name here (Graphify 0.9.112).
                self.out.raw_call(caller, &name, n, Some(&qualifier));
            }
        }
        for child in children(node) {
            self.calls(child, caller, resolver);
        }
    }
}
/// `_pascal_parse_health`: `(bytes inside ERROR nodes, -first error byte)`,
/// lower is better: one ERROR wrapping a whole unit must not outrank a parse
/// that recovered all but a few statements.
fn parse_health(root: tree_sitter::Node<'_>) -> (usize, i64) {
    let (mut covered, mut first) = (0usize, -1i64);
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "ERROR" || node.is_missing() {
            covered += node.end_byte() - node.start_byte();
            if first < 0 || (node.start_byte() as i64) < first {
                first = node.start_byte() as i64;
            }
            continue;
        }
        stack.extend(children(node));
    }
    if covered == 0 {
        (0, 1)
    } else {
        (covered, -first)
    }
}
/// The end of a `//` or `(* *)` comment at `i`; `None` when there is none.
fn skip_comment(source: &[u8], i: usize) -> Option<usize> {
    let n = source.len();
    let find = |pat: &[u8], from: usize| {
        source[from..]
            .windows(pat.len())
            .position(|w| w == pat)
            .map(|p| p + from)
    };
    if source[i..].starts_with(b"//") {
        return Some(find(b"\n", i).map_or(n, |j| j + 1));
    }
    if source[i..].starts_with(b"(*") {
        return Some(find(b"*)", i).map_or(n, |j| j + 2));
    }
    None
}
/// The end of the string literal opening at `i` (just past its quote).
fn skip_string(source: &[u8], mut i: usize) -> usize {
    let n = source.len();
    i += 1;
    while i < n {
        if source[i] == b'\'' {
            if source.get(i + 1) == Some(&b'\'') {
                i += 2;
                continue;
            }
            return i + 1;
        }
        if source[i] == b'\n' {
            return i;
        }
        i += 1;
    }
    i
}
/// `_normalize_pascal_escaped_string_literals`: the leading escaped
/// apostrophe of a literal blanked at identical length.
fn normalize_escaped_string_literals(source: &[u8]) -> Option<Vec<u8>> {
    let mut out = source.to_vec();
    let (mut i, n, mut changed) = (0, source.len(), false);
    while i < n {
        if let Some(next) = skip_comment(source, i) {
            i = next;
            continue;
        }
        if source[i] == b'{' {
            i = source[i..]
                .iter()
                .position(|&b| b == b'}')
                .map_or(n, |p| i + p + 1);
            continue;
        }
        if source[i] == b'\'' {
            let start = i;
            let leading = source.get(i + 1..i + 3) == Some(&b"''"[..]);
            i = skip_string(source, i);
            if leading && i - start >= 4 {
                out[start + 1..start + 3].copy_from_slice(b"xx");
                changed = true;
            }
            continue;
        }
        i += 1;
    }
    changed.then_some(out)
}
/// `_normalize_pascal_compiler_directives`: `{$...}` disguised as an
/// ordinary `{...}` comment at identical length.
fn normalize_compiler_directives(source: &[u8]) -> Option<Vec<u8>> {
    let mut out = source.to_vec();
    let (mut i, n, mut changed) = (0, source.len(), false);
    while i < n {
        if let Some(next) = skip_comment(source, i) {
            i = next;
            continue;
        }
        if source[i] == b'\'' {
            i = skip_string(source, i);
            continue;
        }
        if source[i] == b'{' {
            if source.get(i + 1) == Some(&b'$') {
                out[i + 1] = b' ';
                changed = true;
            }
            i = source[i..]
                .iter()
                .position(|&b| b == b'}')
                .map_or(n, |p| i + p + 1);
            continue;
        }
        i += 1;
    }
    changed.then_some(out)
}
pub fn extract(path: &Path) -> Result<Value> {
    let source = match super::base::read_source_bytes(path, true) {
        Ok(s) => s,
        Err(_) => return Ok(extract_regex(path)),
    };
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&graphicle_tree_sitter_pascal::LANGUAGE.into())
        .map_err(crate::Error::from)?;
    let mut tree = match crate::extractors::base::parse_checked(&mut parser, &source) {
        Ok(tree) => tree,
        // A tree past the depth limit skips the file: the regex fallback is
        // for a unit the grammar could not parse, not for one refused here.
        Err(Some(_)) => {
            return Ok(crate::extract::content_failure(
                json!({"nodes":[],"edges":[],"error":super::base::TOO_DEEP_ERROR}),
            ));
        }
        Err(None) => return Ok(extract_regex(path)),
    };
    // A leading escaped apostrophe in a string, or a compiler directive
    // between a routine header and its `begin`, makes the grammar drop the
    // rest of the unit: those bytes are masked at identical length and the
    // reparse kept only when it parses better. Node text is still read from
    // the original source (Graphify 0.9.112, #5264).
    if tree.root_node().has_error() {
        let masked = normalize_escaped_string_literals(&source);
        let masked = normalize_compiler_directives(masked.as_deref().unwrap_or(&source)).or(masked);
        if let Some(masked) = masked
            && let Some(retry) = crate::extractors::base::parse_or_decline(&mut parser, &masked)
            && parse_health(retry.root_node()) < parse_health(tree.root_node())
        {
            tree = retry;
        }
    }
    let mut e = Extractor {
        source: &source,
        out: Output::new(path),
        bodies: vec![],
        fields_of: HashMap::new(),
        shadow: HashMap::new(),
    };
    e.out.globals = Some(serde_json::Map::new());
    e.walk(tree.root_node(), &e.out.file.clone());
    let records = e
        .bodies
        .iter()
        .map(|(a, _, b, c)| (a.clone(), b.clone(), c.clone()))
        .collect::<Vec<_>>();
    let resolver = CalleeResolver::new(&records, &e.out.edges, &e.out.module);
    for (id, body, _, _) in e.bodies.clone() {
        e.calls(body, &id, &resolver);
    }
    Ok(e.out.finish())
}
pub fn dispatch(r: &Value) -> Result<Value> {
    let text = r["text"].as_str().unwrap_or("");
    let path = Path::new(r["path"].as_str().unwrap_or(""));
    match r["operation"].as_str().unwrap_or("") {
        "pascal.extract" => extract(path),
        "pascal.regex" => Ok(extract_regex(path)),
        "pascal.strip" => Ok(json!(strip_comments(text))),
        "pascal.uses" => Ok(json!(split_uses(text))),
        "pascal.bases" => Ok(json!(split_bases(text))),
        "pascal.sections" => {
            let (a, ai, b, bi) = split_sections(text);
            Ok(json!([
                a,
                text[..ai].chars().count(),
                b,
                text[..bi].chars().count()
            ]))
        }
        "pascal.body" => {
            let start = r["start"].as_u64().unwrap_or(0) as usize;
            let byte = text.char_indices().nth(start).map_or(text.len(), |p| p.0);
            let (a, b) = find_body(text, byte);
            Ok(json!([
                text[..a].chars().count(),
                text[..b].chars().count()
            ]))
        }
        "pascal.resolve" => {
            let records = r["records"]
                .as_array()
                .ok_or("Expected records")?
                .iter()
                .map(|v| {
                    let row = v.as_array().ok_or("Expected record")?;
                    let n = row.len();
                    if n < 3 {
                        return Err(crate::Error::invalid("Expected record fields"));
                    }
                    Ok((
                        row[0].as_str().ok_or("Expected ID")?.to_string(),
                        row[n - 2].as_str().ok_or("Expected owner")?.to_string(),
                        row[n - 1].as_str().ok_or("Expected name")?.to_string(),
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            let resolver = CalleeResolver::new(
                &records,
                r["edges"].as_array().ok_or("Expected edges")?,
                r["module"].as_str().ok_or("Expected module")?,
            );
            Ok(json!(resolver.resolve(
                r["caller"].as_str().ok_or("Expected caller")?,
                r["name"].as_str().ok_or("Expected name")?
            )))
        }
        "pascal.project_root" => Ok(json!(fsutil::path_string(&pascal_paths::project_root(
            path
        )))),
        "pascal.resolve_unit" => Ok(json!(pascal_paths::resolve_unit(
            path,
            r["name"].as_str().ok_or("Expected name")?
        ))),
        "pascal.resolve_class" => Ok(json!(pascal_paths::resolve_class(
            path,
            r["name"].as_str().ok_or("Expected name")?
        ))),
        "pascal.clear" => {
            pascal_paths::clear();
            Ok(Value::Null)
        }
        _ => Err("Unknown Pascal operation".into()),
    }
}
