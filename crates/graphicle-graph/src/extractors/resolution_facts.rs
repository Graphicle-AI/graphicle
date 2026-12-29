// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/resolution.py
//! Parser-derived import, alias, export and type facts.
use super::engine_parser::Parsed;
use super::{
    base::{file_stem, make_id, read_text},
    engine_config::probe_python_module_candidate,
    engine_types::KindName,
    engine_types::{children, first_child, named},
    models::*,
    parse_cache,
    resolution::resolved,
    resolution_js as js,
    resolution_paths::{is_python_package_dir, probe_declared_python_module_candidate},
};
use crate::rcfile::effective_suffix;
use rustc_hash::{FxHashMap, FxHashSet};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};
use tree_sitter::{Language, Node};
/// `make_id` forms of absolute Python module names that more than one scanned
/// file answers to (#3729). Imports of these modules stay unresolved rather
/// than binding to an arbitrary same-named package.
pub type AmbiguousModules = FxHashSet<String>;
/// `_PYTHON_STDLIB_MODULE_NAMES`: the union of Python 3.10 and 3.13
/// `sys.stdlib_module_names`, frozen (sorted) so extraction does not depend on
/// the host interpreter. A bare `import logging` means the standard library, so
/// a loose local `logging.py` (or a namespace dir) never captures it (#4261);
/// a deliberate package shadow (`logging/__init__.py`) still does.
#[rustfmt::skip]
pub const PYTHON_STDLIB_MODULE_NAMES: &[&str] = &[
    "abc", "aifc", "annotationlib", "antigravity", "argparse", "array", "ast", "asynchat",
    "asyncio", "asyncore", "atexit", "audioop", "base64", "bdb", "binascii", "bisect", "builtins",
    "bz2", "cProfile", "calendar", "cgi", "cgitb", "chunk", "cmath", "cmd", "code", "codecs",
    "codeop", "collections", "colorsys", "compileall", "compression", "concurrent",
    "configparser", "contextlib", "contextvars", "copy", "copyreg", "crypt", "csv", "ctypes",
    "curses", "dataclasses", "datetime", "dbm", "decimal", "difflib", "dis", "doctest", "email",
    "encodings", "ensurepip", "enum", "errno", "faulthandler", "fcntl", "filecmp", "fileinput",
    "fnmatch", "fractions", "ftplib", "functools", "gc", "genericpath", "getopt", "getpass",
    "gettext", "glob", "graphlib", "grp", "gzip", "hashlib", "heapq", "hmac", "html", "http",
    "idlelib", "imaplib", "imghdr", "imp", "importlib", "inspect", "io", "ipaddress", "itertools",
    "json", "keyword", "lib2to3", "linecache", "locale", "logging", "lzma", "mailbox", "mailcap",
    "marshal", "math", "mimetypes", "mmap", "modulefinder", "msilib", "msvcrt", "multiprocessing",
    "netrc", "nis", "nntplib", "nt", "ntpath", "nturl2path", "numbers", "opcode", "operator",
    "optparse", "os", "ossaudiodev", "pathlib", "pdb", "pickle", "pickletools", "pipes",
    "pkgutil", "platform", "plistlib", "poplib", "posix", "posixpath", "pprint", "profile",
    "pstats", "pty", "pwd", "py_compile", "pyclbr", "pydoc", "pydoc_data", "pyexpat", "queue",
    "quopri", "random", "re", "readline", "reprlib", "resource", "rlcompleter", "runpy", "sched",
    "secrets", "select", "selectors", "shelve", "shlex", "shutil", "signal", "site", "smtpd",
    "smtplib", "sndhdr", "socket", "socketserver", "spwd", "sqlite3", "sre_compile",
    "sre_constants", "sre_parse", "ssl", "stat", "statistics", "string", "stringprep", "struct",
    "subprocess", "sunau", "symtable", "sys", "sysconfig", "syslog", "tabnanny", "tarfile",
    "telnetlib", "tempfile", "termios", "textwrap", "this", "threading", "time", "timeit",
    "tkinter", "token", "tokenize", "tomllib", "trace", "traceback", "tracemalloc", "tty",
    "turtle", "turtledemo", "types", "typing", "unicodedata", "unittest", "urllib", "uu", "uuid",
    "venv", "warnings", "wave", "weakref", "webbrowser", "winreg", "winsound", "wsgiref",
    "xdrlib", "xml", "xmlrpc", "zipapp", "zipfile", "zipimport", "zlib", "zoneinfo",
];
/// Whether `name` is in [`PYTHON_STDLIB_MODULE_NAMES`].
pub fn is_python_stdlib_module(name: &str) -> bool {
    PYTHON_STDLIB_MODULE_NAMES.binary_search(&name).is_ok()
}
/// Every node under `root` in pre-order, via one cursor instead of a child
/// vector per node.
pub fn walk(root: Node<'_>) -> Vec<Node<'_>> {
    let mut out = Vec::with_capacity(root.descendant_count());
    let mut cursor = root.walk();
    loop {
        out.push(cursor.node());
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return out;
            }
        }
    }
}
/// Parse `path`; masked sources (Vue) bypass the run cache because their bytes
/// differ from the file on disk.
fn parse(
    path: &Path,
    tag: &'static str,
    language: Language,
    source: Option<Vec<u8>>,
) -> Option<parse_cache::Tree> {
    match source {
        Some(source) => parse_cache::parse_bytes(language, source).map(Arc::new),
        None => parse_cache::parse(path, tag, language),
    }
}
/// The grammar [`parse_js_tree`] parses `path` with, when it parses the file's
/// own bytes (`None` for Vue, whose non-script parts are masked first).
pub fn js_parse_tag(path: &Path) -> Option<&'static str> {
    Some(match effective_suffix(path).as_str() {
        ".vue" | ".svelte" => return None,
        ".tsx" => "tsx",
        ".ts" | ".mts" | ".cts" => "typescript",
        _ => "javascript",
    })
}
/// `_js_default_object_members` (Graphify 0.9.102, #4963): the static methods
/// of the object literal a file default-exports directly, by name: the label
/// their node carries (`name()` as written) and its `L<line>`. A spread or a
/// computed key could override any method, so the file then gives none; a
/// name given twice is dropped; getters and setters are no methods.
pub fn js_default_object_members(path: &Path) -> FxHashMap<String, (String, String)> {
    let Some(parsed) = parse_js_tree(path) else {
        return FxHashMap::default();
    };
    let source = &parsed.source;
    for node in named(parsed.tree.root_node()) {
        if node.kind_name() != "export_statement"
            || !children(node).iter().any(|c| c.kind_name() == "default")
        {
            continue;
        }
        let Some(value) = node
            .child_by_field_name("value")
            .filter(|v| v.kind_name() == "object")
        else {
            continue;
        };
        let mut members = FxHashMap::default();
        let mut seen = FxHashSet::default();
        for prop in named(value) {
            if prop.kind_name() == "comment" {
                continue;
            }
            let Some(key) = prop
                .child_by_field_name("name")
                .or_else(|| prop.child_by_field_name("key"))
                .filter(|k| matches!(k.kind_name(), "property_identifier" | "string"))
            else {
                return FxHashMap::default();
            };
            let raw = read_text(key, source);
            if raw.contains('\\') {
                return FxHashMap::default();
            }
            let name = if key.kind_name() == "string" {
                raw.get(1..raw.len().saturating_sub(1))
                    .unwrap_or("")
                    .to_owned()
            } else {
                raw.clone()
            };
            if !seen.insert(name.clone()) {
                members.remove(&name);
                continue;
            }
            if prop.kind_name() == "method_definition"
                && !children(prop)
                    .iter()
                    .any(|c| matches!(c.kind_name(), "get" | "set"))
            {
                members.insert(
                    name,
                    (
                        format!("{raw}()"),
                        format!("L{}", prop.start_position().row + 1),
                    ),
                );
            }
        }
        return members;
    }
    FxHashMap::default()
}
/// `_parse_js_tree`: the grammar follows the file's effective suffix (a
/// project-declared language, #2961).
pub fn parse_js_tree(path: &Path) -> Option<parse_cache::Tree> {
    let suffix = effective_suffix(path);
    let ext = suffix.strip_prefix('.').unwrap_or("");
    let (mut source, mut vue_lang) = (None, None);
    if ext == "vue" || ext == "svelte" {
        // `_read_source_text(path, warn=False)` (0.9.78); the other grammars
        // parse through the run cache, which decodes the same way. A Svelte
        // component's markup is blanked too, so its imports reach their
        // declarations (Graphify 0.9.118, #5399).
        let text = super::base::read_source_text(path, false).ok()?;
        let (s, l) = if ext == "vue" {
            js::vue_mask_non_script(&text)
        } else {
            crate::extract_languages::svelte_mask_non_script(&text)
        };
        source = Some(s.into_bytes());
        vue_lang = l;
    }
    let component = ext == "vue" || ext == "svelte";
    let (tag, lang) = if ext == "tsx" {
        ("tsx", tree_sitter_typescript::LANGUAGE_TSX.into())
    } else if ["ts", "mts", "cts"].contains(&ext)
        || (component && !matches!(vue_lang.as_deref(), Some("js" | "jsx")))
    {
        (
            "typescript",
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        )
    } else {
        ("javascript", tree_sitter_javascript::LANGUAGE.into())
    };
    let typescript = !component && matches!(ext, "ts" | "tsx" | "mts" | "cts");
    let language: Language = lang;
    let parsed = parse(path, tag, language.clone(), source)?;
    // Typed tagged templates (Graphify 0.9.123, 732a3aed, #5590): the same
    // byte-preserving recovery as extraction, so aliased tags keep their
    // calls.
    if typescript {
        let endings = super::typescript_tags::typed_tag_endings(&parsed.source);
        if !endings.is_empty() {
            let mut parser = tree_sitter::Parser::new();
            if parser.set_language(&language).is_ok()
                && let Some(normalized) = super::typescript_tags::mask_ts_tag_type_arguments(
                    &parsed.source,
                    &mut parser,
                    parsed.tree.root_node(),
                    &endings,
                )
            {
                return parse_cache::parse_bytes(language, normalized).map(Arc::new);
            }
        }
    }
    Some(parsed)
}
pub fn parse_python_tree(path: &Path) -> Option<parse_cache::Tree> {
    parse(path, "python", tree_sitter_python::LANGUAGE.into(), None)
}
/// `_js_module_specifier`: the statement's `source` field; an import may
/// also name it as a bare string child, but an `export` only with `from`
/// (`export default "x"` exports a string, it names no module).
pub fn module_specifier(n: Node<'_>, s: &[u8]) -> Option<String> {
    n.child_by_field_name("source")
        .or_else(|| {
            if n.kind_name() == "export_statement" {
                return None;
            }
            // TS `import x = require("./m")`: the string sits inside
            // import_require_clause, the first of the two a child is.
            for c in children(n) {
                if c.kind_name() == "string" {
                    return Some(c);
                }
                if c.kind_name() == "import_require_clause" {
                    return first_child(c, &["string"]);
                }
            }
            None
        })
        .map(|n| {
            read_text(n, s)
                .trim()
                .trim_matches(['\'', '"', '`'])
                .to_string()
        })
        .filter(|s| !s.is_empty())
}
pub fn named_specifiers(n: Node<'_>, s: &[u8], kind: &str) -> Vec<(String, String)> {
    walk(n)
        .into_iter()
        .filter(|c| c.kind_name() == kind)
        .filter_map(|n| {
            let name = read_text(n.child_by_field_name("name")?, s);
            let alias = n
                .child_by_field_name("alias")
                .map(|n| read_text(n, s))
                .unwrap_or_else(|| name.clone());
            (!name.is_empty() && !alias.is_empty()).then_some((name, alias))
        })
        .collect()
}
/// `_js_named_specifiers(..., type_only=True)` (Graphify 0.9.124, #5614):
/// the pairs of the specifiers marked `type`.
fn type_specifiers(n: Node<'_>, s: &[u8], kind: &str) -> FxHashSet<(String, String)> {
    walk(n)
        .into_iter()
        .filter(|c| c.kind_name() == kind && has_type_keyword(*c))
        .filter_map(|n| {
            let name = read_text(n.child_by_field_name("name")?, s);
            let alias = n
                .child_by_field_name("alias")
                .map(|n| read_text(n, s))
                .unwrap_or_else(|| name.clone());
            (!name.is_empty() && !alias.is_empty()).then_some((name, alias))
        })
        .collect()
}
/// `_js_has_type_keyword`: a bare `type` keyword child.
fn has_type_keyword(n: Node<'_>) -> bool {
    children(n)
        .iter()
        .any(|c| c.kind_name() == "type" && !c.is_named())
}
/// `_js_export_statement_is_type_only` (Graphify 0.9.124, #5614): `export
/// type ...`, including `export type * from` that the grammar recovers with
/// an ERROR at `type`.
fn export_statement_is_type_only(n: Node<'_>, s: &[u8]) -> bool {
    has_type_keyword(n)
        || (children(n).iter().any(|c| c.kind_name() == "*")
            && named(n)
                .iter()
                .any(|c| c.kind_name() == "ERROR" && read_text(*c, s) == "type"))
}
/// `_js_in_owned_body`: `n` or an ancestor spans one of `bodies`.
fn in_owned_body(n: Node<'_>, bodies: &std::collections::BTreeSet<(usize, usize)>) -> bool {
    let mut node = Some(n);
    while let Some(c) = node {
        if bodies.contains(&(c.start_byte(), c.end_byte())) {
            return true;
        }
        node = c.parent();
    }
    false
}
/// `_collect_js_module_value_bindings` (Graphify 0.9.124, #5614): the
/// top-level function declarations and `const` aliases of the file.
fn js_module_value_bindings(root: Node<'_>, s: &[u8], f: &mut JsFileFacts) {
    for statement in named(root) {
        let declaration = if statement.kind_name() == "export_statement" {
            statement.child_by_field_name("declaration")
        } else {
            Some(statement)
        };
        let Some(declaration) = declaration else {
            continue;
        };
        match declaration.kind_name() {
            "function_declaration" | "generator_function_declaration" => {
                if let Some(name) = declaration.child_by_field_name("name") {
                    f.function_lines.push((
                        read_text(name, s).into(),
                        (declaration.start_position().row + 1) as i64,
                    ));
                }
            }
            "lexical_declaration"
                if declaration
                    .child_by_field_name("kind")
                    .is_some_and(|k| k.kind_name() == "const") =>
            {
                for (alias, target) in lexical_aliases(declaration, s) {
                    f.value_aliases.push((alias.into(), target.into()));
                }
            }
            _ => {}
        }
    }
}
fn lexical_aliases(n: Node<'_>, s: &[u8]) -> Vec<(String, String)> {
    if n.kind_name() != "lexical_declaration" {
        return vec![];
    }
    children(n)
        .into_iter()
        .filter(|n| n.kind_name() == "variable_declarator")
        .filter_map(|n| {
            let name = n.child_by_field_name("name")?;
            let value = n
                .child_by_field_name("value")
                .filter(|v| matches!(v.kind_name(), "identifier" | "type_identifier"))?;
            Some((read_text(name, s), read_text(value, s)))
        })
        .collect()
}
fn exported_names(n: Node<'_>, s: &[u8]) -> Vec<String> {
    let Some(d) = n.child_by_field_name("declaration") else {
        return vec![];
    };
    if matches!(
        d.kind_name(),
        "lexical_declaration" | "variable_declaration"
    ) {
        let mut out = lexical_aliases(d, s)
            .into_iter()
            .map(|(a, _)| a)
            .collect::<Vec<_>>();
        for name in named(d)
            .into_iter()
            .filter(|n| n.kind_name() == "variable_declarator")
            .filter_map(|n| n.child_by_field_name("name"))
            .filter(|n| n.kind_name() == "identifier")
        {
            let name = read_text(name, s);
            if !out.contains(&name) {
                out.push(name);
            }
        }
        out
    } else if [
        "class_declaration",
        "abstract_class_declaration",
        "interface_declaration",
        "type_alias_declaration",
        "function_declaration",
    ]
    .contains(&d.kind_name())
    {
        d.child_by_field_name("name")
            .map(|n| vec![read_text(n, s)])
            .unwrap_or_default()
    } else {
        vec![]
    }
}
pub fn top_bodies<'t>(
    path: &Path,
    root: Node<'t>,
    s: &[u8],
    python: bool,
) -> Vec<(String, Node<'t>)> {
    let mut top = vec![];
    for n in children(root) {
        if !python && n.kind_name() == "export_statement" && first_child(n, &["string"]).is_none() {
            top.extend(children(n).into_iter().filter(|n| {
                matches!(
                    n.kind_name(),
                    "function_declaration" | "lexical_declaration"
                )
            }));
        } else {
            top.push(n);
        }
    }
    let stem = file_stem(path);
    let mut out = vec![];
    // Python: a decorated definition is unwrapped, and the methods of a
    // top-level class are walked too, so an aliased import call (`from m
    // import f as g` then `g()`) made there is linked (Graphify 0.9.110,
    // #5214).
    let definition = |n: Node<'t>| {
        if n.kind_name() == "decorated_definition" {
            n.child_by_field_name("definition")
        } else {
            Some(n)
        }
    };
    for n in top {
        let Some(n) = (if python { definition(n) } else { Some(n) }) else {
            continue;
        };
        if python
            && n.kind_name() == "class_definition"
            && let (Some(class), Some(body)) =
                (n.child_by_field_name("name"), n.child_by_field_name("body"))
        {
            let class = read_text(class, s);
            for member in children(body) {
                let Some(method) =
                    definition(member).filter(|m| m.kind_name() == "function_definition")
                else {
                    continue;
                };
                if let (Some(name), Some(method_body)) = (
                    method.child_by_field_name("name"),
                    method.child_by_field_name("body"),
                ) {
                    out.push((
                        make_id([stem.as_str(), class.as_str(), read_text(name, s).as_str()]),
                        method_body,
                    ));
                }
            }
            continue;
        }
        if n.kind_name()
            == if python {
                "function_definition"
            } else {
                "function_declaration"
            }
        {
            if let (Some(name), Some(body)) =
                (n.child_by_field_name("name"), n.child_by_field_name("body"))
            {
                out.push((make_id([stem.as_str(), read_text(name, s).as_str()]), body));
            }
        } else if !python && n.kind_name() == "lexical_declaration" {
            for d in children(n)
                .into_iter()
                .filter(|n| n.kind_name() == "variable_declarator")
            {
                if let (Some(name), Some(value)) = (
                    d.child_by_field_name("name"),
                    d.child_by_field_name("value")
                        .filter(|v| v.kind_name() == "arrow_function"),
                ) {
                    out.push((make_id([stem.as_str(), read_text(name, s).as_str()]), value));
                }
            }
        }
    }
    out
}
pub fn call_identifier(n: Node<'_>, s: &[u8], python: bool) -> Option<String> {
    if n.kind_name() != if python { "call" } else { "call_expression" } {
        return None;
    }
    let f = n.child_by_field_name("function").or_else(|| {
        if python {
            None
        } else {
            named(n).into_iter().next()
        }
    })?;
    if f.kind_name() == "identifier" || (!python && f.kind_name() == "type_identifier") {
        Some(read_text(f, s))
    } else {
        None
    }
}
/// Declarations whose `type_parameters` name generic parameters in scope
/// (`_TS_GENERIC_DECL_TYPES`, Graphify 0.9.125, 2360070c).
const TS_GENERIC_DECL_TYPES: [&str; 12] = [
    "class_declaration",
    "abstract_class_declaration",
    "class",
    "interface_declaration",
    "method_definition",
    "method_signature",
    "abstract_method_signature",
    "function_declaration",
    "function_signature",
    "function_expression",
    "arrow_function",
    "type_alias_declaration",
];
/// `_ts_type_parameters_in_scope` (Graphify 0.9.125, 2360070c, #5689): the
/// generic type parameter names declared by `n` and every declaration
/// around it. A type named by one of them is the parameter, not an imported
/// type of the same name.
pub fn ts_type_parameters_in_scope(n: Node<'_>, s: &[u8]) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut current = Some(n);
    while let Some(decl) = current {
        if TS_GENERIC_DECL_TYPES.contains(&decl.kind_name()) {
            for params in children(decl)
                .into_iter()
                .filter(|c| c.kind_name() == "type_parameters")
            {
                for param in children(params)
                    .into_iter()
                    .filter(|c| c.kind_name() == "type_parameter")
                {
                    let name = param
                        .child_by_field_name("name")
                        .or_else(|| first_child(param, &["type_identifier"]));
                    if let Some(name) = name {
                        let text = read_text(name, s).trim().to_string();
                        if !text.is_empty() {
                            names.insert(text);
                        }
                    }
                }
            }
        }
        current = decl.parent();
    }
    names
}
/// `_ts_collect_type_refs`: a type annotation's type names with their role;
/// an unqualified name in `skip` (a generic type parameter in scope) is
/// none (Graphify 0.9.125, 2360070c).
pub fn ts_collect_type_refs(
    n: Option<Node<'_>>,
    s: &[u8],
    generic: bool,
    out: &mut Vec<(String, String)>,
    skip: &HashSet<String>,
) {
    let Some(n) = n else { return };
    let primitive = |name: &str| {
        [
            "string",
            "number",
            "boolean",
            "any",
            "unknown",
            "void",
            "never",
            "object",
            "null",
            "undefined",
            "bigint",
            "symbol",
            "this",
        ]
        .contains(&name)
    };
    let push = |out: &mut Vec<(String, String)>, raw: String, generic: bool| {
        let name = raw.rsplit('.').next().unwrap_or("");
        if !name.is_empty() && !primitive(name) {
            out.push((
                name.into(),
                if generic { "generic_arg" } else { "type" }.into(),
            ));
        }
    };
    if matches!(n.kind_name(), "identifier" | "type_identifier") {
        let name = read_text(n, s);
        if !skip.contains(&name) {
            push(out, name, generic);
        }
        return;
    }
    if n.kind_name() == "nested_type_identifier" {
        push(out, read_text(n, s), generic);
        return;
    }
    if n.kind_name() == "generic_type" {
        if let Some(name) = n
            .child_by_field_name("name")
            .or_else(|| first_child(n, &["type_identifier", "nested_type_identifier"]))
        {
            let text = read_text(name, s);
            let unqualified = name.kind_name() != "nested_type_identifier";
            if !(unqualified && skip.contains(text.rsplit('.').next().unwrap_or(""))) {
                push(out, text, generic);
            }
        }
        if let Some(args) = first_child(n, &["type_arguments"]) {
            for a in named(args) {
                ts_collect_type_refs(Some(a), s, true, out, skip);
            }
        }
        return;
    }
    if n.is_named() {
        for c in named(n) {
            ts_collect_type_refs(Some(c), s, generic, out, skip);
        }
    }
}
/// The base names of a JS/TS heritage clause, a namespace-qualified one as
/// written (`base.Animal`, Graphify 0.9.133, #6145).
pub fn heritage_entries(n: Node<'_>, s: &[u8]) -> Vec<String> {
    named(n)
        .into_iter()
        .filter_map(|n| match n.kind_name() {
            "identifier" | "type_identifier" | "nested_type_identifier" | "member_expression" => {
                Some(read_text(n, s))
            }
            "generic_type" => n
                .child_by_field_name("name")
                .or_else(|| {
                    first_child(
                        n,
                        &[
                            "type_identifier",
                            "nested_type_identifier",
                            "identifier",
                            "member_expression",
                        ],
                    )
                })
                .map(|n| read_text(n, s)),
            _ => None,
        })
        // A name written over several lines reads as one on a single line.
        .map(|name| name.split('.').map(str::trim).collect::<Vec<_>>().join("."))
        // Dotted identifiers only: a call or an index in the path names none.
        .filter(|name| {
            name.split('.')
                .all(|part| crate::extract_python::is_identifier(&part.replace('$', "_")))
        })
        .collect()
}
/// The relation of a JS/TS use, as [`JsUse`] keeps it.
#[derive(Clone, Copy)]
enum UseRelation {
    Calls,
    References,
    Inherits,
    Implements,
}
impl UseRelation {
    fn as_str(self) -> &'static str {
        match self {
            Self::Calls => "calls",
            Self::References => "references",
            Self::Inherits => "inherits",
            Self::Implements => "implements",
        }
    }
}
/// The context of a JS/TS use, as [`JsUse`] keeps it.
#[derive(Clone, Copy)]
enum UseContext {
    Call,
    Type,
    GenericArg,
    ParameterType,
    ReturnType,
    Field,
}
impl UseContext {
    fn as_str(self) -> &'static str {
        match self {
            Self::Call => "call",
            Self::Type => "type",
            Self::GenericArg => "generic_arg",
            Self::ParameterType => "parameter_type",
            Self::ReturnType => "return_type",
            Self::Field => "field",
        }
    }
}
fn use_refs(
    id: &str,
    n: Option<Node<'_>>,
    s: &[u8],
    line: i64,
    context: UseContext,
    f: &mut JsFileFacts,
    skip: &HashSet<String>,
) {
    let mut refs = vec![];
    ts_collect_type_refs(n, s, false, &mut refs, skip);
    for (name, role) in refs {
        let source = f.source(id);
        f.members.push(JsUse {
            scoped: None,
            scoped_local: false,
            local_name: name.into(),
            line,
            source,
            relation: UseRelation::References,
            context: if role == "generic_arg" {
                UseContext::GenericArg
            } else {
                context
            },
        });
    }
}
fn ts_class_members(n: Node<'_>, s: &[u8], id: &str, f: &mut JsFileFacts) {
    for child in children(n) {
        let mut clauses = vec![];
        if child.kind_name() == "class_heritage" {
            clauses = children(child)
                .into_iter()
                .filter(|c| matches!(c.kind_name(), "extends_clause" | "implements_clause"))
                .map(|c| {
                    (
                        c,
                        if c.kind_name() == "extends_clause" {
                            UseRelation::Inherits
                        } else {
                            UseRelation::Implements
                        },
                    )
                })
                .collect();
            if clauses.is_empty() {
                clauses.push((child, UseRelation::Inherits));
            }
        } else if child.kind_name() == "extends_type_clause" {
            clauses.push((child, UseRelation::Inherits));
        }
        for (c, relation) in clauses {
            for name in heritage_entries(c, s) {
                let source = f.source(id);
                f.members.push(JsUse {
                    scoped: None,
                    scoped_local: false,
                    local_name: name.into(),
                    line: (c.start_position().row + 1) as i64,
                    source,
                    relation,
                    context: UseContext::Type,
                });
            }
        }
    }
    if let Some(body) = n.child_by_field_name("body") {
        let class_skip = ts_type_parameters_in_scope(n, s);
        for m in children(body) {
            let line = (m.start_position().row + 1) as i64;
            if [
                "method_definition",
                "method_signature",
                "abstract_method_signature",
            ]
            .contains(&m.kind_name())
            {
                let method_skip = ts_type_parameters_in_scope(m, s);
                let Some(name) = m.child_by_field_name("name") else {
                    continue;
                };
                let mid = make_id([id, read_text(name, s).as_str()]);
                if let Some(params) = m.child_by_field_name("parameters") {
                    for p in children(params).into_iter().filter(|p| {
                        matches!(p.kind_name(), "required_parameter" | "optional_parameter")
                    }) {
                        use_refs(
                            &mid,
                            p.child_by_field_name("type"),
                            s,
                            line,
                            UseContext::ParameterType,
                            f,
                            &method_skip,
                        );
                    }
                }
                use_refs(
                    &mid,
                    m.child_by_field_name("return_type"),
                    s,
                    line,
                    UseContext::ReturnType,
                    f,
                    &method_skip,
                );
            } else if matches!(
                m.kind_name(),
                "public_field_definition" | "property_signature"
            ) {
                use_refs(
                    id,
                    first_child(m, &["type_annotation"]),
                    s,
                    line,
                    UseContext::Field,
                    f,
                    &class_skip,
                );
            }
        }
    }
}
/// An exported declaration of a JS/TS file.
struct JsDeclaration {
    name: Box<str>,
    line: i64,
}
/// A named or default import from the module `target`, an index into the
/// file's [`JsFileFacts::targets`].
struct JsImport {
    local_name: Box<str>,
    imported_name: Box<str>,
    target: u32,
    line: i64,
    /// A module-level ESM value import (`runtime_module_binding`, Graphify
    /// 0.9.124, #5614).
    runtime: bool,
}
/// A lexical alias (`const a = b`).
struct JsAlias {
    alias: Box<str>,
    target_name: Box<str>,
    line: i64,
}
/// `export * as name from 'target'`.
struct JsNamespaceExport {
    exported_name: Box<str>,
    target: u32,
    line: i64,
    type_only: bool,
}
/// `export * from 'target'`.
struct JsStarExport {
    target: u32,
    line: i64,
    type_only: bool,
}
/// A named export, re-exported from `target` when it has one.
struct JsExport {
    exported_name: Box<str>,
    local_name: Option<Box<str>>,
    target: Option<u32>,
    target_name: Option<Box<str>>,
    line: i64,
    type_only: bool,
    /// An exported interface or type alias, never a runtime binding
    /// (Graphify 0.9.124, #5614).
    type_declaration: bool,
}
/// A use of a name by the body or class `source`, an index into the file's
/// [`JsFileFacts::sources`].
struct JsUse {
    local_name: Box<str>,
    line: i64,
    source: u32,
    relation: UseRelation,
    context: UseContext,
    /// A call through a scoped const alias of an imported value: the module
    /// (an index into the file's targets) and the name it imports
    /// (`scoped_import`, Graphify 0.9.124, #5614).
    scoped: Option<(u32, Box<str>)>,
    /// A same-file call through a scoped `const alias = localFn` binding,
    /// resolved against the module-level function declarations
    /// (`scoped_local_function`, Graphify 0.9.125, 3532f01e).
    scoped_local: bool,
}
/// One JS/TS file's facts, bucketed by the pass that produced them, so files
/// can be processed independently and still be read pass by pass in path
/// order, exactly as four sequential passes over every file append them. The
/// file's path, each statement's module path and each use's source id are
/// stored once rather than in every fact: the facts are kept from the file's
/// extraction until assembly reads them.
#[derive(Default)]
pub struct JsFileFacts {
    /// The path the facts were derived for: the file of every fact.
    path: PathBuf,
    /// Module paths, one per statement naming a module.
    targets: Vec<PathBuf>,
    /// Source ids of the uses, stored once per run of uses sharing one.
    sources: Vec<Box<str>>,
    /// Pass 1: declarations, imports and lexical aliases.
    declarations: Vec<JsDeclaration>,
    imports: Vec<JsImport>,
    aliases: Vec<JsAlias>,
    /// Pass 2: namespace, star and named exports.
    namespace_exports: Vec<JsNamespaceExport>,
    star_exports: Vec<JsStarExport>,
    exports: Vec<JsExport>,
    /// Pass 3: calls from top-level bodies.
    calls: Vec<JsUse>,
    /// Pass 4: class and interface member type references.
    members: Vec<JsUse>,
    /// Top-level `const alias = target` bindings, exported or not
    /// (`js_module_value_aliases`, Graphify 0.9.124, #5614).
    value_aliases: Vec<(Box<str>, Box<str>)>,
    /// Top-level function declarations, exported or not, with their line
    /// (`js_module_function_lines`).
    function_lines: Vec<(Box<str>, i64)>,
}
impl JsFileFacts {
    fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            ..Self::default()
        }
    }
    fn target(&mut self, path: PathBuf) -> u32 {
        self.targets.push(path);
        (self.targets.len() - 1) as u32
    }
    fn source(&mut self, id: &str) -> u32 {
        if self.sources.last().is_none_or(|last| **last != *id) {
            self.sources.push(id.into());
        }
        (self.sources.len() - 1) as u32
    }
    /// Drops the room the passes left spare.
    fn shrink(&mut self) {
        self.targets.shrink_to_fit();
        self.sources.shrink_to_fit();
        self.declarations.shrink_to_fit();
        self.imports.shrink_to_fit();
        self.aliases.shrink_to_fit();
        self.namespace_exports.shrink_to_fit();
        self.star_exports.shrink_to_fit();
        self.exports.shrink_to_fit();
        self.calls.shrink_to_fit();
        self.members.shrink_to_fit();
        self.value_aliases.shrink_to_fit();
        self.function_lines.shrink_to_fit();
    }
}
/// `nodes` is [`walk`] of the file's tree: one pre-order walk serves every
/// whole-file pass below.
fn js_declarations_imports(
    path: &Path,
    parsed: &Parsed,
    nodes: &[Node<'_>],
    f: &mut JsFileFacts,
    owned_bodies: &std::collections::BTreeSet<(usize, usize)>,
) {
    let s = &parsed.source;
    js_module_value_bindings(parsed.tree.root_node(), s, f);
    for &n in nodes {
        let line = (n.start_position().row + 1) as i64;
        if n.kind_name() == "export_statement" {
            for name in exported_names(n, s) {
                f.declarations.push(JsDeclaration {
                    name: name.into(),
                    line,
                });
            }
        }
        // CommonJS (Graphify 0.9.102, #4688): `module.exports = Name` and
        // `exports.X = ...` are exports, and a whole-module `const X =
        // require('./m')` is a default import, as ESM `import X from './m'`.
        if n.kind_name() == "expression_statement" {
            cjs_export_facts(n, s, line, f);
            continue;
        }
        if matches!(
            n.kind_name(),
            "lexical_declaration" | "variable_declaration"
        ) {
            for declarator in children(n)
                .into_iter()
                .filter(|c| c.kind_name() == "variable_declarator")
            {
                let Some(local) = cjs_require_binding(declarator, s) else {
                    continue;
                };
                let Some((_, raw)) =
                    require_call_and_specifier(declarator.child_by_field_name("value"), s)
                else {
                    continue;
                };
                let Some(target) =
                    js::resolve_js_module_path(&raw, path.parent()).map(|p| resolved(&p))
                else {
                    continue;
                };
                let target = f.target(target);
                // Also a namespace import, for member calls (0.9.106, #5114).
                for imported in ["*", "default"] {
                    f.imports.push(JsImport {
                        runtime: false,
                        local_name: local.as_str().into(),
                        imported_name: imported.into(),
                        target,
                        line,
                    });
                }
            }
            continue;
        }
        if n.kind_name() == "import_statement"
            && let Some(raw) = module_specifier(n, s)
            && let Some(target) =
                js::resolve_js_module_path(&raw, path.parent()).map(|p| resolved(&p))
        {
            let specifiers = named_specifiers(n, s, "import_specifier");
            let default =
                first_child(n, &["import_clause"]).and_then(|c| first_child(c, &["identifier"]));
            // TS `import X = require("./m")`: a default import (0.9.102).
            let required = children(n)
                .into_iter()
                .filter(|c| c.kind_name() == "import_require_clause")
                .filter_map(|c| first_child(c, &["identifier"]))
                .map(|name| read_text(name, s))
                .filter(|name| !name.is_empty())
                .collect::<Vec<_>>();
            let namespace = namespace_import_name(n, s);
            if specifiers.is_empty()
                && default.is_none()
                && required.is_empty()
                && namespace.is_none()
            {
                continue;
            }
            let target = f.target(target);
            // A module-level value import (Graphify 0.9.124, #5614).
            let runtime =
                n.parent().is_some_and(|p| p.kind_name() == "program") && !has_type_keyword(n);
            let type_imports = if runtime {
                type_specifiers(n, s, "import_specifier")
            } else {
                FxHashSet::default()
            };
            for (imported, local) in specifiers {
                f.imports.push(JsImport {
                    runtime: runtime && !type_imports.contains(&(imported.clone(), local.clone())),
                    local_name: local.into(),
                    imported_name: imported.into(),
                    target,
                    line,
                });
            }
            if let Some(name) = default {
                f.imports.push(JsImport {
                    runtime,
                    local_name: read_text(name, s).into(),
                    imported_name: "default".into(),
                    target,
                    line,
                });
            }
            if let Some(name) = namespace {
                f.imports.push(JsImport {
                    runtime: false,
                    local_name: name.into(),
                    imported_name: "*".into(),
                    target,
                    line,
                });
            }
            for name in required {
                for imported in ["*", "default"] {
                    f.imports.push(JsImport {
                        runtime: false,
                        local_name: name.as_str().into(),
                        imported_name: imported.into(),
                        target,
                        line,
                    });
                }
            }
        }
    }
    for &n in nodes {
        // Aliases inside an owned callable are its own (Graphify 0.9.124).
        if n.kind_name() != "lexical_declaration"
            || (!owned_bodies.is_empty() && in_owned_body(n, owned_bodies))
        {
            continue;
        }
        for (alias, target) in lexical_aliases(n, s) {
            f.aliases.push(JsAlias {
                alias: alias.into(),
                target_name: target.into(),
                line: (n.start_position().row + 1) as i64,
            });
        }
    }
}
/// `_js_require_call_and_specifier` (Graphify 0.9.102): the call and the
/// specifier of a literal `require('...')` (or `require('...').x`).
fn require_call_and_specifier<'t>(value: Option<Node<'t>>, s: &[u8]) -> Option<(Node<'t>, String)> {
    let mut node = value?;
    if node.kind_name() == "member_expression" {
        node = node.child_by_field_name("object")?;
    }
    if node.kind_name() != "call_expression" {
        return None;
    }
    let function = node.child_by_field_name("function")?;
    if function.kind_name() != "identifier" || read_text(function, s) != "require" {
        return None;
    }
    let args = node.child_by_field_name("arguments")?;
    let raw = children(args)
        .into_iter()
        .find(|a| a.kind_name() == "string")
        .map(|a| {
            read_text(a, s)
                .trim_matches(['\'', '"', '`', ' '])
                .to_string()
        })?;
    (!raw.is_empty()).then_some((node, raw))
}
/// `_js_namespace_import_name` (Graphify 0.9.106, #5114): the local
/// binding `Foo` of `import * as Foo from './x'`.
fn namespace_import_name(n: Node<'_>, s: &[u8]) -> Option<String> {
    for child in children(n) {
        let namespace = match child.kind_name() {
            "import_clause" => children(child)
                .into_iter()
                .find(|c| c.kind_name() == "namespace_import"),
            "namespace_import" => Some(child),
            _ => None,
        };
        if let Some(namespace) = namespace
            && let Some(name) = children(namespace)
                .into_iter()
                .find(|c| c.kind_name() == "identifier")
        {
            return Some(read_text(name, s)).filter(|n| !n.is_empty());
        }
    }
    None
}
/// `_js_cjs_require_bindings`: the local name of a whole-module
/// `const X = require('./m')` declarator (not `require('./m').y` or a
/// destructuring, which already import structurally).
fn cjs_require_binding(declarator: Node<'_>, s: &[u8]) -> Option<String> {
    let value = declarator
        .child_by_field_name("value")
        .filter(|v| v.kind_name() == "call_expression")?;
    require_call_and_specifier(Some(value), s)?;
    let name = declarator
        .child_by_field_name("name")
        .filter(|n| n.kind_name() == "identifier")?;
    let local = read_text(name, s);
    (!local.is_empty()).then_some(local)
}
/// `_js_cjs_default_export_local`: the local name a `module.exports = ...`
/// right side exports, through chained assignments (`module.exports =
/// exports = Foo`, Graphify 0.9.102).
fn cjs_default_export_local(right: Node<'_>, s: &[u8]) -> Option<String> {
    let mut node = right;
    while node.kind_name() == "assignment_expression" {
        node = node.child_by_field_name("right")?;
    }
    let name = match node.kind_name() {
        "identifier" => Some(node),
        "class"
        | "class_declaration"
        | "function"
        | "function_declaration"
        | "generator_function"
        | "generator_function_declaration" => node.child_by_field_name("name"),
        _ => None,
    }?;
    Some(read_text(name, s)).filter(|n| !n.is_empty())
}
/// `_js_cjs_export_facts`: `module.exports = Name` is the default export
/// (and `Name`), `module.exports = { a, b: c }` names its keys, and
/// `exports.X = ...` / `module.exports.X = ...` exports `X`; a bare
/// `exports = Name` only rebinds the local `exports` (Graphify 0.9.102).
fn cjs_export_facts(n: Node<'_>, s: &[u8], line: i64, f: &mut JsFileFacts) {
    let mut export = |exported: String, local: String| {
        f.exports.push(JsExport {
            type_declaration: false,
            exported_name: exported.into(),
            local_name: Some(local.into()),
            target: None,
            target_name: None,
            line,
            type_only: false,
        });
    };
    let Some(assign) = children(n)
        .into_iter()
        .find(|c| c.kind_name() == "assignment_expression")
    else {
        return;
    };
    let (Some(left), Some(right)) = (
        assign.child_by_field_name("left"),
        assign.child_by_field_name("right"),
    ) else {
        return;
    };
    if read_text(left, s) == "module.exports" {
        if let Some(local) = cjs_default_export_local(right, s) {
            export("default".into(), local.clone());
            if local != "default" {
                export(local.clone(), local);
            }
        } else if right.kind_name() == "object" {
            for prop in children(right) {
                if prop.kind_name() == "shorthand_property_identifier" {
                    let name = read_text(prop, s);
                    if !name.is_empty() {
                        export(name.clone(), name);
                    }
                } else if prop.kind_name() == "method_definition" {
                    // `module.exports = { f() {} }` (0.9.106, #5114).
                    let name = prop
                        .child_by_field_name("name")
                        .map(|n| read_text(n, s))
                        .unwrap_or_default();
                    if !name.is_empty() {
                        export(name.clone(), name);
                    }
                } else if prop.kind_name() == "pair"
                    && let Some(key) = prop.child_by_field_name("key")
                {
                    let exported = read_text(key, s);
                    let local = prop
                        .child_by_field_name("value")
                        .filter(|v| v.kind_name() == "identifier")
                        .map(|v| read_text(v, s))
                        .filter(|v| !v.is_empty())
                        .unwrap_or_else(|| exported.clone());
                    if !exported.is_empty() {
                        export(exported, local);
                    }
                }
            }
        }
        return;
    }
    if left.kind_name() != "member_expression" {
        return;
    }
    let (Some(object), Some(property)) = (
        left.child_by_field_name("object"),
        left.child_by_field_name("property"),
    ) else {
        return;
    };
    let exported = read_text(property, s);
    if exported.is_empty() || !matches!(read_text(object, s).as_str(), "exports" | "module.exports")
    {
        return;
    }
    let local = cjs_default_export_local(right, s).unwrap_or_else(|| exported.clone());
    export(exported, local);
}
fn js_exports(path: &Path, parsed: &Parsed, nodes: &[Node<'_>], f: &mut JsFileFacts) {
    let s = &parsed.source;
    for &n in nodes.iter().filter(|n| n.kind_name() == "export_statement") {
        let line = (n.start_position().row + 1) as i64;
        let clause = first_child(n, &["export_clause"]);
        let type_only = export_statement_is_type_only(n, s);
        if let Some(raw) = module_specifier(n, s) {
            let Some(target) =
                js::resolve_js_module_path(&raw, path.parent()).map(|p| resolved(&p))
            else {
                continue;
            };
            let target = f.target(target);
            let namespace =
                first_child(n, &["namespace_export"]).and_then(|n| first_child(n, &["identifier"]));
            if let Some(name) = namespace {
                f.namespace_exports.push(JsNamespaceExport {
                    exported_name: read_text(name, s).into(),
                    target,
                    line,
                    type_only,
                });
            } else if children(n).iter().any(|n| n.kind_name() == "*") {
                f.star_exports.push(JsStarExport {
                    target,
                    line,
                    type_only,
                });
            }
            if let Some(clause) = clause {
                let typed = type_specifiers(clause, s, "export_specifier");
                for (original, exported) in named_specifiers(clause, s, "export_specifier") {
                    let type_only =
                        type_only || typed.contains(&(original.clone(), exported.clone()));
                    f.exports.push(JsExport {
                        type_declaration: false,
                        exported_name: exported.into(),
                        local_name: None,
                        target: Some(target),
                        target_name: Some(original.into()),
                        line,
                        type_only,
                    });
                }
            }
            continue;
        }
        if let Some(clause) = clause {
            let typed = type_specifiers(clause, s, "export_specifier");
            for (local, exported) in named_specifiers(clause, s, "export_specifier") {
                let type_only = type_only || typed.contains(&(local.clone(), exported.clone()));
                f.exports.push(JsExport {
                    type_declaration: false,
                    exported_name: exported.into(),
                    local_name: Some(local.into()),
                    target: None,
                    target_name: None,
                    line,
                    type_only,
                });
            }
            continue;
        }
        let type_declaration = n.child_by_field_name("declaration").is_some_and(|d| {
            matches!(
                d.kind_name(),
                "interface_declaration" | "type_alias_declaration"
            )
        });
        for name in exported_names(n, s) {
            f.exports.push(JsExport {
                type_declaration,
                exported_name: name.as_str().into(),
                local_name: Some(name.into()),
                target: None,
                target_name: None,
                line,
                type_only: false,
            });
        }
        if children(n).iter().any(|c| c.kind_name() == "default") {
            let name = n
                .child_by_field_name("declaration")
                .and_then(|d| d.child_by_field_name("name"))
                .or_else(|| {
                    n.child_by_field_name("value")
                        .filter(|v| v.kind_name() == "identifier")
                });
            if let Some(name) = name {
                f.exports.push(JsExport {
                    type_declaration: false,
                    exported_name: "default".into(),
                    local_name: Some(read_text(name, s).into()),
                    target: None,
                    target_name: None,
                    line,
                    type_only: false,
                });
            }
        }
    }
}
/// Graphify 0.9.123 (#5593): what a TypeScript file's extraction recorded
/// of its explicitly owned callables (`_ts_owned_callable_bodies`,
/// `_ts_local_call_offsets`), and the unresolved plain calls those callables
/// make, as (caller, callee, line).
#[derive(Default, Clone, Debug)]
pub struct TsCallableScope {
    pub bodies: FxHashMap<String, (usize, usize)>,
    pub local_call_offsets: std::collections::BTreeSet<usize>,
    pub calls: Vec<(String, String, i64)>,
    /// `_ts_import_alias_calls` (Graphify 0.9.124, #5614): (caller,
    /// imported local name, line).
    pub import_alias_calls: Vec<(String, String, i64)>,
    /// `_ts_local_alias_calls` (Graphify 0.9.125, 3532f01e): (caller,
    /// module-level function name, line).
    pub local_alias_calls: Vec<(String, String, i64)>,
}
impl TsCallableScope {
    /// The scope a file's result records; `None` when it owns no callable
    /// body and binds no call locally (Graphify 0.9.124, #5612).
    pub fn from_result(
        bodies: Option<&serde_json::Value>,
        offsets: Option<&serde_json::Value>,
        alias_calls: Option<&serde_json::Value>,
        local_alias_calls: Option<&serde_json::Value>,
    ) -> Option<Self> {
        let empty = serde_json::Map::new();
        let bodies = bodies
            .and_then(serde_json::Value::as_object)
            .unwrap_or(&empty);
        let triples = |v: Option<&serde_json::Value>| -> Vec<(String, String, i64)> {
            v.and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| {
                    let v = v.as_array()?;
                    Some((
                        v.first()?.as_str()?.to_string(),
                        v.get(1)?.as_str()?.to_string(),
                        v.get(2)?.as_i64()?,
                    ))
                })
                .collect()
        };
        let local_alias_calls = triples(local_alias_calls);
        if bodies.is_empty()
            && offsets
                .and_then(serde_json::Value::as_array)
                .is_none_or(Vec::is_empty)
            && local_alias_calls.is_empty()
        {
            return None;
        }
        let span = |v: &serde_json::Value| -> Option<(usize, usize)> {
            let a = v.as_array()?;
            Some((a.first()?.as_u64()? as usize, a.get(1)?.as_u64()? as usize))
        };
        Some(Self {
            bodies: bodies
                .iter()
                .filter_map(|(id, v)| Some((id.clone(), span(v)?)))
                .collect(),
            local_call_offsets: offsets
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_u64().map(|v| v as usize))
                .collect(),
            calls: vec![],
            import_alias_calls: triples(alias_calls),
            local_alias_calls,
        })
    }
}
/// [`walk`] that neither yields nor enters a node spanning one of `skip`.
fn walk_skipping<'t>(
    root: Node<'t>,
    skip: &std::collections::BTreeSet<(usize, usize)>,
) -> Vec<Node<'t>> {
    if skip.is_empty() {
        return walk(root);
    }
    let mut out = vec![];
    let mut cursor = root.walk();
    loop {
        let n = cursor.node();
        if !skip.contains(&(n.start_byte(), n.end_byte())) {
            out.push(n);
            if cursor.goto_first_child() {
                continue;
            }
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return out;
            }
        }
    }
}
fn js_calls(path: &Path, parsed: &Parsed, f: &mut JsFileFacts, scope: Option<&TsCallableScope>) {
    let s = &parsed.source;
    // The structural pass walked each explicitly owned callable with its own
    // caller: its body and the calls bound to a local binding are skipped
    // here (Graphify 0.9.123, #5593).
    let skip: std::collections::BTreeSet<(usize, usize)> = scope
        .map(|sc| sc.bodies.values().copied().collect())
        .unwrap_or_default();
    let skip_calls = scope.map(|sc| &sc.local_call_offsets);
    for (id, body) in top_bodies(path, parsed.tree.root_node(), s, false) {
        for n in walk_skipping(body, &skip) {
            if skip_calls.is_some_and(|c| c.contains(&n.start_byte())) {
                continue;
            }
            if let Some(name) = call_identifier(n, s, false) {
                let source = f.source(&id);
                f.calls.push(JsUse {
                    scoped: None,
                    scoped_local: false,
                    local_name: name.into(),
                    line: (n.start_position().row + 1) as i64,
                    source,
                    relation: UseRelation::Calls,
                    context: UseContext::Call,
                });
            }
        }
    }
}
impl JsFileFacts {
    /// The owned callables' plain calls the extraction left unresolved,
    /// each from its own caller (Graphify 0.9.123, #5593).
    fn push_scope_calls(&mut self, scope: &TsCallableScope) {
        self.push_owned_calls(scope);
        // Calls through a scoped const alias of a module-level value import
        // name that import's module and binding (Graphify 0.9.124, #5614).
        for (caller, imported, line) in &scope.import_alias_calls {
            let mut origins = self
                .imports
                .iter()
                .filter(|i| i.runtime && *i.local_name == **imported)
                .map(|i| (i.target, i.imported_name.clone()));
            let (Some(origin), None) = (origins.next(), origins.next()) else {
                continue;
            };
            let source = self.source(caller);
            self.calls.push(JsUse {
                scoped: Some(origin),
                scoped_local: false,
                local_name: imported.as_str().into(),
                line: *line,
                source,
                relation: UseRelation::Calls,
                context: UseContext::Call,
            });
        }
        // Same-file calls through a scoped `const alias = localFn` binding
        // (Graphify 0.9.125, 3532f01e).
        for (caller, target, line) in &scope.local_alias_calls {
            let source = self.source(caller);
            self.calls.push(JsUse {
                scoped: None,
                scoped_local: true,
                local_name: target.as_str().into(),
                line: *line,
                source,
                relation: UseRelation::Calls,
                context: UseContext::Call,
            });
        }
    }
    fn push_owned_calls(&mut self, scope: &TsCallableScope) {
        for (caller, callee, line) in &scope.calls {
            if scope.bodies.contains_key(caller) {
                let source = self.source(caller);
                self.calls.push(JsUse {
                    scoped: None,
                    scoped_local: false,
                    local_name: callee.as_str().into(),
                    line: *line,
                    source,
                    relation: UseRelation::Calls,
                    context: UseContext::Call,
                });
            }
        }
    }
}
fn js_members(path: &Path, parsed: &Parsed, nodes: &[Node<'_>], f: &mut JsFileFacts) {
    let s = &parsed.source;
    for &n in nodes.iter().filter(|n| {
        [
            "class_declaration",
            "abstract_class_declaration",
            "interface_declaration",
        ]
        .contains(&n.kind_name())
    }) {
        if let Some(name) = n.child_by_field_name("name") {
            let name = read_text(name, s);
            if !name.is_empty() {
                let id = make_id([file_stem(path).as_str(), name.as_str()]);
                ts_class_members(n, s, &id, f);
            }
        }
    }
}
#[cfg(all(test, unix))]
fn js_file_facts(path: &Path, parsed: &Parsed) -> JsFileFacts {
    js_file_facts_with(path, parsed, None)
}
fn js_file_facts_with(
    path: &Path,
    parsed: &Parsed,
    scope: Option<&TsCallableScope>,
) -> JsFileFacts {
    let mut out = JsFileFacts::new(path);
    let nodes = walk(parsed.tree.root_node());
    let owned = scope
        .map(|sc| sc.bodies.values().copied().collect())
        .unwrap_or_default();
    js_declarations_imports(path, parsed, &nodes, &mut out, &owned);
    js_exports(path, parsed, &nodes, &mut out);
    js_calls(path, parsed, &mut out, scope);
    js_members(path, parsed, &nodes, &mut out);
    out.shrink();
    out
}
/// What [`collect_js`] reads from one JS/TS file's tree, derived by the file's
/// extraction from the tree it parsed, so assembly does not parse the file
/// again. It is used only for the same bytes and the same source corpus
/// (module paths resolve against the corpus), else the file is parsed.
pub struct JsSyntax {
    digest: (usize, u64),
    corpus: Option<js::SourceCorpus>,
    facts: JsFileFacts,
    /// Whether the facts skipped owned callables.
    scoped: bool,
}
/// The kind under which [`JsSyntax`] is kept in the run cache.
pub const JS_SYNTAX: &str = "js_syntax";
fn source_digest(source: &[u8]) -> (usize, u64) {
    use std::hash::Hasher;
    let mut h = rustc_hash::FxHasher::default();
    h.write(source);
    (source.len(), h.finish())
}
/// `parsed` is `path`'s own bytes parsed with the grammar named `tag`; when
/// that is the parse [`collect_js`] would make, its facts are computed now.
/// `scope` is what the same extraction recorded of the file's owned
/// callables.
pub fn js_syntax(
    path: &Path,
    tag: &str,
    parsed: &Parsed,
    scope: Option<&TsCallableScope>,
) -> Option<JsSyntax> {
    (js_parse_tag(path) == Some(tag)).then(|| JsSyntax {
        digest: source_digest(&parsed.source),
        corpus: js::current_source_corpus(),
        facts: js_file_facts_with(path, parsed, scope),
        scoped: scope.is_some(),
    })
}
/// Whether corpora are the same set, comparing contents once per distinct
/// kept corpus (every file of one extraction shares one).
struct CorpusCheck {
    current: Option<js::SourceCorpus>,
    seen: std::sync::Mutex<Vec<(usize, bool)>>,
}
impl CorpusCheck {
    fn matches(&self, kept: &Option<js::SourceCorpus>) -> bool {
        match (kept, &self.current) {
            (None, None) => true,
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => true,
            (Some(a), Some(b)) => {
                let key = Arc::as_ptr(a) as usize;
                let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((_, same)) = seen.iter().find(|(k, _)| *k == key) {
                    return *same;
                }
                let same = a == b;
                seen.push((key, same));
                same
            }
            _ => false,
        }
    }
}
/// The facts the file's extraction kept, when they describe the bytes the
/// file holds now and were resolved against the current corpus.
fn kept_js_facts(
    path: &Path,
    check: &CorpusCheck,
    scope: Option<&TsCallableScope>,
) -> Option<JsFileFacts> {
    let kept = parse_cache::take_facts(JS_SYNTAX, path)?
        .downcast::<JsSyntax>()
        .ok()?;
    let source = parse_cache::read(path).ok()?;
    (source_digest(&source) == kept.digest
        && check.matches(&kept.corpus)
        && kept.scoped == scope.is_some())
    .then_some(kept.facts)
}
/// Every JS/TS file's facts among `paths`, in path order.
pub fn collect_js_files(paths: &[PathBuf]) -> Vec<JsFileFacts> {
    collect_js_files_with(paths, &FxHashMap::default())
}
/// [`collect_js_files`] with the TypeScript owned-callable scopes of the
/// files' results, by path (Graphify 0.9.123, #5593).
pub fn collect_js_files_with(
    paths: &[PathBuf],
    scopes: &FxHashMap<PathBuf, TsCallableScope>,
) -> Vec<JsFileFacts> {
    let paths = paths
        .iter()
        .filter(|p| JS_CACHE_BYPASS_SUFFIXES.contains(&effective_suffix(p).as_str()))
        .collect::<Vec<_>>();
    // Paths that name one file (a symlink beside its target) are read as one
    // unit, in path order; every other path is a unit of its own.
    let keys = paths.iter().map(|p| resolved(p)).collect::<Vec<_>>();
    let mut unit_of: FxHashMap<&PathBuf, usize> = FxHashMap::default();
    let mut units: Vec<Vec<usize>> = Vec::with_capacity(paths.len());
    for (i, key) in keys.iter().enumerate() {
        match unit_of.entry(key) {
            std::collections::hash_map::Entry::Occupied(unit) => units[*unit.get()].push(i),
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(units.len());
                units.push(vec![i]);
            }
        }
    }
    drop(unit_of);
    // Each unit's facts depend only on its own trees and the filesystem, so
    // the units are processed in parallel (each tree is freed as soon as its
    // unit is done) against this thread's source corpus. A file whose
    // extraction kept its facts this run is not parsed again.
    let corpus = js::current_source_corpus();
    let check = CorpusCheck {
        current: corpus.clone(),
        seen: Default::default(),
    };
    // Module paths and grammars follow this thread's language overrides.
    let overrides = crate::rcfile::snapshot();
    let done = parse_cache::par_map(&units, |unit| {
        overrides.install();
        let _corpus = js::enter_source_corpus(corpus.clone());
        if let [i] = unit[..] {
            let path = paths[i];
            let scope = scopes.get(path);
            let mut facts = match kept_js_facts(path, &check, scope) {
                Some(kept) => kept,
                None => match parse_js_tree(path) {
                    Some(parsed) => js_file_facts_with(path, &parsed, scope),
                    None => return vec![JsFileFacts::default()],
                },
            };
            if let Some(scope) = scope {
                facts.push_scope_calls(scope);
            }
            return vec![facts];
        }
        js_shared_file_facts(&unit.iter().map(|&i| paths[i]).collect::<Vec<_>>(), scopes)
    });
    let mut out = Vec::with_capacity(paths.len());
    out.resize_with(paths.len(), JsFileFacts::default);
    for (unit, facts) in units.iter().zip(done) {
        for (&i, facts) in unit.iter().zip(facts) {
            out[i] = facts;
        }
    }
    out
}
/// The facts of `paths`, which name one file, in path order: each path's
/// first pass reads the tree parsed from that path, and every path's later
/// passes read the tree parsed last, as sequential passes over one table of
/// trees by file did. Only these trees are held, not every file's.
fn js_shared_file_facts(
    paths: &[&PathBuf],
    scopes: &FxHashMap<PathBuf, TsCallableScope>,
) -> Vec<JsFileFacts> {
    let mut out = paths
        .iter()
        .map(|p| JsFileFacts::new(p))
        .collect::<Vec<_>>();
    let mut last = None;
    for (path, facts) in paths.iter().zip(&mut out) {
        // Facts kept for one path of the file are not read: its later passes
        // follow the tree parsed last.
        drop(parse_cache::take_facts(JS_SYNTAX, path));
        let Some(parsed) = parse_js_tree(path) else {
            continue;
        };
        let owned = scopes
            .get(*path)
            .map(|sc| sc.bodies.values().copied().collect())
            .unwrap_or_default();
        js_declarations_imports(path, &parsed, &walk(parsed.tree.root_node()), facts, &owned);
        last = Some(parsed);
    }
    if let Some(parsed) = &last {
        let nodes = walk(parsed.tree.root_node());
        for (path, facts) in paths.iter().zip(&mut out) {
            js_exports(path, parsed, &nodes, facts);
            let scope = scopes.get(*path);
            js_calls(path, parsed, facts, scope);
            if let Some(scope) = scope {
                facts.push_scope_calls(scope);
            }
            js_members(path, parsed, &nodes, facts);
        }
    }
    out
}
/// `_collect_js_symbol_resolution_facts(exports_only=True)` (Graphify
/// 0.9.123, #5595): the imports, lexical aliases and exports of the
/// top-level statements of `path`, without declarations, calls or members.
/// `export const A = B` nests its declaration in the export statement: without
/// it an alias to an imported `B` would be missed (Graphify 0.9.134, #6314).
fn js_export_facts(path: &Path) -> JsFileFacts {
    let mut f = JsFileFacts::new(path);
    if let Some(parsed) = parse_js_tree(path) {
        let nodes: Vec<Node<'_>> = named(parsed.tree.root_node())
            .into_iter()
            .flat_map(|n| [Some(n), n.child_by_field_name("declaration")])
            .flatten()
            .collect();
        js_declarations_imports(path, &parsed, &nodes, &mut f, &Default::default());
        js_exports(path, &parsed, &nodes, &mut f);
        f.declarations.clear();
    }
    f
}
impl JsFileFacts {
    /// The modules this file's re-exports name.
    fn export_targets(&self) -> impl Iterator<Item = &PathBuf> + '_ {
        self.exports
            .iter()
            .filter_map(|e| e.target)
            .chain(self.star_exports.iter().map(|e| e.target))
            .chain(self.namespace_exports.iter().map(|e| e.target))
            .map(|t| &self.targets[t as usize])
    }
}
/// `_collect_js_reexport_context` (Graphify 0.9.123, #5595): an incremental
/// run reads the export facts of unchanged JS/TS modules the fresh batch
/// reaches through imports and re-exports, so a changed caller resolves
/// through a barrel as in a full build. A module is read only when a context
/// file node names it under `root` (the live inventory); re-export chains
/// are followed, and of a module's imports only those its re-exported local
/// bindings (through const aliases) use. Each module read adds one entry to
/// `files` holding only those facts; its graph records stay its own.
pub fn collect_js_reexport_context(
    paths: &[PathBuf],
    root: &Path,
    context_nodes: &[serde_json::Value],
    files: &mut Vec<JsFileFacts>,
) {
    let mut pending: std::collections::VecDeque<PathBuf> = files
        .iter()
        .flat_map(|f| {
            f.imports
                .iter()
                .map(|i| f.targets[i.target as usize].clone())
        })
        .collect();
    for f in files.iter() {
        pending.extend(
            f.exports
                .iter()
                .filter_map(|e| e.target)
                .map(|t| f.targets[t as usize].clone()),
        );
    }
    for f in files.iter() {
        pending.extend(
            f.star_exports
                .iter()
                .map(|e| f.targets[e.target as usize].clone()),
        );
    }
    for f in files.iter() {
        pending.extend(
            f.namespace_exports
                .iter()
                .map(|e| f.targets[e.target as usize].clone()),
        );
    }
    if pending.is_empty() {
        return;
    }
    let root = resolved(root);
    let mut live: FxHashSet<PathBuf> = FxHashSet::default();
    for n in context_nodes {
        let source = n["source_file"].as_str().unwrap_or("");
        // A file node is the live inventory entry, including barrels with no
        // declarations of their own; the label of a file that shares its
        // name names the directory too (Graphify 0.9.134, #6312).
        if source.is_empty()
            || !crate::build_labels::is_file_node_label(&n["label"], &n["source_file"])
        {
            continue;
        }
        if let Some(path) = super::resolution::js_source_path(source, &root)
            && path.starts_with(&root)
            && JS_CACHE_BYPASS_SUFFIXES.contains(&effective_suffix(&path).as_str())
        {
            live.insert(path);
        }
    }
    if live.is_empty() {
        return;
    }
    let mut seen: FxHashSet<PathBuf> = paths.iter().map(|p| resolved(p)).collect();
    // Scoped import calls also follow runtime const aliases (Graphify
    // 0.9.124, #5614).
    let collect_runtime = files
        .iter()
        .any(|f| f.calls.iter().any(|u| u.scoped.is_some() || u.scoped_local));
    while let Some(path) = pending.pop_front() {
        if seen.contains(&path) || !live.contains(&path) {
            continue;
        }
        seen.insert(path.clone());
        let mut exports = js_export_facts(&path);
        pending.extend(exports.export_targets().cloned());
        // A local re-export can name an imported binding, possibly through
        // const aliases: those imports are followed, not the module's
        // ordinary implementation dependencies.
        let mut bindings: FxHashSet<Box<str>> = exports
            .exports
            .iter()
            .filter_map(|e| e.local_name.clone())
            .collect();
        let mut aliases: FxHashMap<&str, &str> = FxHashMap::default();
        for a in &exports.aliases {
            aliases.insert(&a.alias, &a.target_name);
        }
        let mut runtime: FxHashMap<&str, std::collections::BTreeSet<&str>> = FxHashMap::default();
        if collect_runtime {
            for (alias, target) in &exports.value_aliases {
                runtime.entry(alias).or_default().insert(target);
            }
        }
        let mut frontier: Vec<Box<str>> = bindings.iter().cloned().collect();
        let mut i = 0;
        while i < frontier.len() {
            if let Some(target) = aliases.get(&*frontier[i])
                && !bindings.contains(*target)
            {
                bindings.insert((*target).into());
                frontier.push((*target).into());
            }
            for target in runtime.get(&*frontier[i]).into_iter().flatten() {
                if !bindings.contains(*target) {
                    bindings.insert((*target).into());
                    frontier.push((*target).into());
                }
            }
            i += 1;
        }
        drop(aliases);
        drop(runtime);
        exports.imports.retain(|i| bindings.contains(&i.local_name));
        pending.extend(
            exports
                .imports
                .iter()
                .map(|i| exports.targets[i.target as usize].clone()),
        );
        files.push(exports);
    }
}
/// Appends every JS/TS file's facts among `paths` to `f`, kind by kind in
/// path order, the calls of every file before their member uses.
pub fn collect_js(paths: &[PathBuf], f: &mut SymbolResolutionFacts) {
    append_js_facts(collect_js_files(paths), f);
}
/// Appends `files`' facts to `f` as [`collect_js`] does.
fn append_js_facts(files: Vec<JsFileFacts>, f: &mut SymbolResolutionFacts) {
    let facts = PassFacts::new(files, SymbolResolutionFacts::default());
    f.declarations.extend(
        facts
            .declarations()
            .map(|d| SymbolDeclarationFact::new(d.file_path.into(), d.name.into(), d.line)),
    );
    f.imports.extend(facts.imports().map(|i| {
        SymbolImportFact::new(
            i.file_path.into(),
            i.local_name.into(),
            i.target_path.into(),
            i.imported_name.into(),
            i.line,
        )
        .scoped(i.scope_id.map(str::to_string))
    }));
    f.aliases.extend(facts.aliases().map(|a| {
        SymbolAliasFact::new(
            a.file_path.into(),
            a.alias.into(),
            a.target_name.into(),
            a.line,
        )
    }));
    f.namespace_exports
        .extend(facts.namespace_exports().map(|n| NamespaceExportFact {
            file_path: n.file_path.into(),
            exported_name: n.exported_name.into(),
            target_path: n.target_path.into(),
            line: n.line,
            type_only: n.type_only,
        }));
    f.star_exports
        .extend(facts.star_exports().map(|s| StarExportFact {
            file_path: s.file_path.into(),
            target_path: s.target_path.into(),
            line: s.line,
            type_only: s.type_only,
        }));
    f.exports.extend(facts.exports().map(|e| {
        SymbolExportFact::reexport(
            e.file_path.into(),
            e.exported_name.into(),
            e.line,
            e.local_name.map(Into::into),
            e.target_path.map(Into::into),
            e.target_name.map(Into::into),
            e.type_only,
        )
    }));
    // A scoped import use has no form among the plain facts.
    f.uses.extend(
        facts
            .js_uses()
            .filter(|u| u.scoped_import.is_none() && !u.scoped_local)
            .map(|u| {
                SymbolUseFact::new(
                    u.file_path.into(),
                    u.source_id.into(),
                    u.local_name.into(),
                    u.relation.into(),
                    u.context.into(),
                    u.line,
                )
            }),
    );
}
/// A declaration as a resolution pass reads it, from either form of facts.
pub(crate) struct DeclarationRef<'a> {
    pub(crate) file_path: &'a Path,
    pub(crate) name: &'a str,
    pub(crate) line: i64,
}
/// An import as a resolution pass reads it.
pub(crate) struct ImportRef<'a> {
    pub(crate) file_path: &'a Path,
    pub(crate) local_name: &'a str,
    pub(crate) target_path: &'a Path,
    pub(crate) imported_name: &'a str,
    pub(crate) line: i64,
    /// The function a Python import is local to; `None` at module level.
    pub(crate) scope_id: Option<&'a str>,
    /// A module-level ESM value import (Graphify 0.9.124, #5614).
    pub(crate) runtime: bool,
    /// A package `__init__.py` import that leaves its name bound
    /// (Graphify 0.9.130, #6030).
    pub(crate) python_reexport: bool,
}
/// A lexical alias as a resolution pass reads it.
pub(crate) struct AliasRef<'a> {
    pub(crate) file_path: &'a Path,
    pub(crate) alias: &'a str,
    pub(crate) target_name: &'a str,
    pub(crate) line: i64,
}
/// A namespace export as a resolution pass reads it.
pub(crate) struct NamespaceExportRef<'a> {
    pub(crate) file_path: &'a Path,
    pub(crate) exported_name: &'a str,
    pub(crate) target_path: &'a Path,
    pub(crate) line: i64,
    pub(crate) type_only: bool,
}
/// A star export as a resolution pass reads it.
pub(crate) struct StarExportRef<'a> {
    pub(crate) file_path: &'a Path,
    pub(crate) target_path: &'a Path,
    pub(crate) line: i64,
    pub(crate) type_only: bool,
}
/// A named export as a resolution pass reads it.
pub(crate) struct ExportRef<'a> {
    pub(crate) file_path: &'a Path,
    pub(crate) exported_name: &'a str,
    pub(crate) line: i64,
    pub(crate) local_name: Option<&'a str>,
    pub(crate) target_path: Option<&'a Path>,
    pub(crate) target_name: Option<&'a str>,
    pub(crate) type_only: bool,
    /// An exported interface or type alias (Graphify 0.9.124, #5614).
    pub(crate) type_declaration: bool,
}
/// A use as a resolution pass reads it.
pub(crate) struct UseRef<'a> {
    pub(crate) file_path: &'a Path,
    pub(crate) source_id: &'a str,
    pub(crate) local_name: &'a str,
    pub(crate) relation: &'a str,
    pub(crate) context: &'a str,
    pub(crate) line: i64,
    /// The module and name of a scoped const alias's import (Graphify
    /// 0.9.124, #5614).
    pub(crate) scoped_import: Option<(&'a Path, &'a str)>,
    /// A same-file `const alias = localFn` call (Graphify 0.9.125,
    /// 3532f01e).
    pub(crate) scoped_local: bool,
}
impl<'a> From<&'a SymbolUseFact> for UseRef<'a> {
    fn from(u: &'a SymbolUseFact) -> Self {
        UseRef {
            file_path: &u.file_path,
            source_id: &u.source_id,
            local_name: &u.local_name,
            relation: &u.relation,
            context: &u.context,
            line: u.line,
            scoped_import: None,
            scoped_local: false,
        }
    }
}
/// `uses` of the file `f` as a resolution pass reads them.
fn js_use_refs<'a>(f: &'a JsFileFacts, uses: &'a [JsUse]) -> impl Iterator<Item = UseRef<'a>> {
    uses.iter().map(move |u| UseRef {
        file_path: &f.path,
        source_id: &f.sources[u.source as usize],
        local_name: &u.local_name,
        relation: u.relation.as_str(),
        context: u.context.as_str(),
        line: u.line,
        scoped_import: u
            .scoped
            .as_ref()
            .map(|(t, name)| (f.targets[*t as usize].as_path(), &**name)),
        scoped_local: u.scoped_local,
    })
}
/// The facts one symbol-resolution pass applies: every JS/TS file's facts in
/// path order, then the facts given whole (Python's, or a caller's). Each kind
/// reads in the order [`collect_js`] and then [`collect_python`] append it,
/// and each can be freed once its last reader is done.
#[derive(Default)]
pub struct PassFacts {
    js: Vec<JsFileFacts>,
    rest: SymbolResolutionFacts,
}
impl PassFacts {
    pub fn new(js: Vec<JsFileFacts>, rest: SymbolResolutionFacts) -> Self {
        Self { js, rest }
    }
    pub(crate) fn declarations(&self) -> impl Iterator<Item = DeclarationRef<'_>> {
        let js = self.js.iter().flat_map(|f| {
            f.declarations.iter().map(move |d| DeclarationRef {
                file_path: &f.path,
                name: &d.name,
                line: d.line,
            })
        });
        js.chain(self.rest.declarations.iter().map(|d| DeclarationRef {
            file_path: &d.file_path,
            name: &d.name,
            line: d.line,
        }))
    }
    pub(crate) fn imports(&self) -> impl Iterator<Item = ImportRef<'_>> {
        let js = self.js.iter().flat_map(|f| {
            f.imports.iter().map(move |i| ImportRef {
                file_path: &f.path,
                local_name: &i.local_name,
                target_path: &f.targets[i.target as usize],
                imported_name: &i.imported_name,
                line: i.line,
                scope_id: None,
                runtime: i.runtime,
                python_reexport: false,
            })
        });
        js.chain(self.rest.imports.iter().map(|i| ImportRef {
            file_path: &i.file_path,
            local_name: &i.local_name,
            target_path: &i.target_path,
            imported_name: &i.imported_name,
            line: i.line,
            scope_id: i.scope_id.as_deref(),
            runtime: false,
            python_reexport: i.python_reexport,
        }))
    }
    pub(crate) fn aliases(&self) -> impl Iterator<Item = AliasRef<'_>> {
        let js = self.js.iter().flat_map(|f| {
            f.aliases.iter().map(move |a| AliasRef {
                file_path: &f.path,
                alias: &a.alias,
                target_name: &a.target_name,
                line: a.line,
            })
        });
        js.chain(self.rest.aliases.iter().map(|a| AliasRef {
            file_path: &a.file_path,
            alias: &a.alias,
            target_name: &a.target_name,
            line: a.line,
        }))
    }
    pub(crate) fn namespace_exports(&self) -> impl Iterator<Item = NamespaceExportRef<'_>> {
        let js = self.js.iter().flat_map(|f| {
            f.namespace_exports.iter().map(move |n| NamespaceExportRef {
                file_path: &f.path,
                exported_name: &n.exported_name,
                target_path: &f.targets[n.target as usize],
                line: n.line,
                type_only: n.type_only,
            })
        });
        js.chain(
            self.rest
                .namespace_exports
                .iter()
                .map(|n| NamespaceExportRef {
                    file_path: &n.file_path,
                    exported_name: &n.exported_name,
                    target_path: &n.target_path,
                    line: n.line,
                    type_only: n.type_only,
                }),
        )
    }
    pub(crate) fn star_exports(&self) -> impl Iterator<Item = StarExportRef<'_>> {
        let js = self.js.iter().flat_map(|f| {
            f.star_exports.iter().map(move |s| StarExportRef {
                file_path: &f.path,
                target_path: &f.targets[s.target as usize],
                line: s.line,
                type_only: s.type_only,
            })
        });
        js.chain(self.rest.star_exports.iter().map(|s| StarExportRef {
            file_path: &s.file_path,
            target_path: &s.target_path,
            line: s.line,
            type_only: s.type_only,
        }))
    }
    pub(crate) fn exports(&self) -> impl Iterator<Item = ExportRef<'_>> {
        let js = self.js.iter().flat_map(|f| {
            f.exports.iter().map(move |e| ExportRef {
                file_path: &f.path,
                exported_name: &e.exported_name,
                line: e.line,
                local_name: e.local_name.as_deref(),
                target_path: e.target.map(|t| f.targets[t as usize].as_path()),
                target_name: e.target_name.as_deref(),
                type_only: e.type_only,
                type_declaration: e.type_declaration,
            })
        });
        js.chain(self.rest.exports.iter().map(|e| ExportRef {
            file_path: &e.file_path,
            exported_name: &e.exported_name,
            line: e.line,
            local_name: e.local_name.as_deref(),
            target_path: e.target_path.as_deref(),
            target_name: e.target_name.as_deref(),
            type_only: e.type_only,
            type_declaration: false,
        }))
    }
    /// Whether a JS/TS call goes through a scoped const alias of an import
    /// (`has_scoped_import_calls`, Graphify 0.9.124, #5614).
    pub(crate) fn has_scoped_uses(&self) -> bool {
        self.js
            .iter()
            .any(|f| f.calls.iter().any(|u| u.scoped.is_some() || u.scoped_local))
    }
    /// `js_module_value_aliases`: (file, alias, target).
    pub(crate) fn value_aliases(&self) -> impl Iterator<Item = (&Path, &str, &str)> {
        self.js.iter().flat_map(|f| {
            f.value_aliases
                .iter()
                .map(move |(a, t)| (f.path.as_path(), &**a, &**t))
        })
    }
    /// `js_module_function_lines`: (file, name, line).
    pub(crate) fn function_lines(&self) -> impl Iterator<Item = (&Path, &str, i64)> {
        self.js.iter().flat_map(|f| {
            f.function_lines
                .iter()
                .map(move |(n, l)| (f.path.as_path(), &**n, *l))
        })
    }
    pub(crate) fn module_imports(&self) -> &[(PathBuf, PathBuf, i64, String)] {
        &self.rest.module_imports
    }
    /// The JS/TS uses: every file's calls, then every file's member uses.
    pub(crate) fn js_uses(&self) -> impl Iterator<Item = UseRef<'_>> {
        let calls = self.js.iter().flat_map(|f| js_use_refs(f, &f.calls));
        calls.chain(self.js.iter().flat_map(|f| js_use_refs(f, &f.members)))
    }
    /// The uses given whole, which follow [`Self::js_uses`].
    pub(crate) fn take_rest_uses(&mut self) -> Vec<SymbolUseFact> {
        std::mem::take(&mut self.rest.uses)
    }
    pub(crate) fn free_declarations(&mut self) {
        self.js.iter_mut().for_each(|f| f.declarations = Vec::new());
        self.rest.declarations = Vec::new();
    }
    pub(crate) fn free_aliases(&mut self) {
        self.js.iter_mut().for_each(|f| f.aliases = Vec::new());
        self.rest.aliases = Vec::new();
    }
    pub(crate) fn free_star_exports(&mut self) {
        self.js.iter_mut().for_each(|f| f.star_exports = Vec::new());
        self.rest.star_exports = Vec::new();
    }
    pub(crate) fn free_namespace_exports(&mut self) {
        self.js
            .iter_mut()
            .for_each(|f| f.namespace_exports = Vec::new());
        self.rest.namespace_exports = Vec::new();
    }
    pub(crate) fn free_exports(&mut self) {
        self.js.iter_mut().for_each(|f| f.exports = Vec::new());
        self.rest.exports = Vec::new();
    }
    /// Frees the imports, and the module paths once nothing else reads them.
    pub(crate) fn free_imports(&mut self) {
        for f in &mut self.js {
            f.imports = Vec::new();
            if f.star_exports.is_empty()
                && f.namespace_exports.is_empty()
                && f.exports.is_empty()
                && f.calls.iter().all(|u| u.scoped.is_none())
            {
                f.targets = Vec::new();
            }
        }
        self.rest.imports = Vec::new();
    }
    pub(crate) fn free_module_imports(&mut self) {
        self.rest.module_imports = Vec::new();
    }
}
pub fn python_import_from_module(n: Node<'_>, s: &[u8]) -> Option<(usize, String)> {
    let mut level = 0;
    let mut module = String::new();
    for c in children(n) {
        if c.kind_name() == "import" {
            break;
        }
        if c.kind_name() == "relative_import" {
            let raw = read_text(c, s);
            level = raw.chars().take_while(|c| *c == '.').count();
            module = raw.trim_start_matches('.').into();
            if let Some(d) = first_child(c, &["dotted_name"]) {
                module = read_text(d, s);
            }
        } else if c.kind_name() == "dotted_name" {
            module = read_text(c, s);
        }
    }
    if level == 0 && module.is_empty() {
        None
    } else {
        Some((level, module))
    }
}
/// `(imported name, local binding)` pairs of a Python import, including a
/// `*` wildcard as `("*", "*")` (`extract._python_import_bindings`).
pub fn python_import_bindings(n: Node<'_>, s: &[u8]) -> Vec<(String, String)> {
    let mut past = false;
    let mut out = vec![];
    for c in children(n) {
        if c.kind_name() == "import" {
            past = true;
            continue;
        }
        if !past {
            continue;
        }
        match c.kind_name() {
            "dotted_name" => {
                let name = read_text(c, s);
                let local = name.rsplit('.').next().unwrap_or("").into();
                out.push((name, local));
            }
            "aliased_import" => {
                let Some(name) = c.child_by_field_name("name") else {
                    continue;
                };
                let name = read_text(name, s);
                let local = c
                    .child_by_field_name("alias")
                    .map(|n| read_text(n, s))
                    .unwrap_or_else(|| name.rsplit('.').next().unwrap_or("").into());
                out.push((name, local));
            }
            "wildcard_import" => out.push(("*".into(), "*".into())),
            _ => {}
        }
    }
    out
}
pub fn python_imported_names(n: Node<'_>, s: &[u8]) -> Vec<(String, String)> {
    let mut past = false;
    let mut out = vec![];
    for c in children(n) {
        if c.kind_name() == "import" {
            past = true;
            continue;
        }
        if !past {
            continue;
        }
        if c.kind_name() == "dotted_name" {
            let name = read_text(c, s);
            // `import a.b` binds `a`; `from m import a` binds `a` (Graphify
            // 0.9.115, #5229).
            let local = if n.kind_name() == "import_statement" {
                name.split('.').next().unwrap_or("").into()
            } else {
                name.rsplit('.').next().unwrap_or("").into()
            };
            out.push((name, local));
        } else if c.kind_name() == "aliased_import"
            && let Some(name) = c.child_by_field_name("name")
        {
            let name = read_text(name, s);
            let local = c
                .child_by_field_name("alias")
                .map(|n| read_text(n, s))
                .unwrap_or_else(|| name.rsplit('.').next().unwrap_or("").into());
            out.push((name, local));
        }
    }
    out
}
/// Dotted package namespace of a scan root nested below package directories.
/// `…/Company/Apps/Team`, whose parents through `Company` contain
/// `__init__.py`, becomes `Company.Apps.Team`; a root at the package boundary
/// has no prefix to project (#3843).
fn scan_root_namespace(root: &Path) -> Option<String> {
    let root = resolved(root);
    let mut parts = vec![root.file_name()?.to_string_lossy().into_owned()];
    let mut current = root.parent();
    while let Some(parent) = current {
        if !crate::inputs::is_file(&parent.join("__init__.py")) {
            break;
        }
        parts.push(parent.file_name()?.to_string_lossy().into_owned());
        current = parent.parent();
    }
    if parts.len() <= 1 {
        return None;
    }
    parts.reverse();
    Some(parts.join("."))
}

fn projected_python_module(module: &str, root: &Path) -> Option<PathBuf> {
    let namespace = scan_root_namespace(root)?;
    let stripped = module.strip_prefix(&namespace)?;
    if !stripped.is_empty() && !stripped.starts_with('.') {
        return None;
    }
    let stripped = stripped.trim_start_matches('.');
    Some(if stripped.is_empty() {
        root.to_path_buf()
    } else {
        root.join(stripped.replace('.', "/"))
    })
}

pub fn resolve_python_module_path(
    module: &str,
    current: &Path,
    root: &Path,
    level: usize,
) -> Option<PathBuf> {
    let rel = module.replace('.', "/");
    if level > 0 {
        let mut base = current.parent().unwrap_or(Path::new("."));
        for _ in 1..level {
            base = base.parent().unwrap_or(base);
        }
        return probe_python_module_candidate(&if module.is_empty() {
            base.to_path_buf()
        } else {
            base.join(rel)
        });
    }
    // A bare absolute import of a stdlib name means the stdlib module: only a
    // package initializer (a deliberate shadow) may answer it, never a loose
    // same-named module or namespace directory (#4261).
    let stdlib_shadow = is_python_stdlib_module(module.split('.').next().unwrap_or(""));
    let accept = |candidate: Option<PathBuf>| {
        candidate.filter(|c| {
            !stdlib_shadow
                || c.file_name()
                    .is_some_and(|n| n == "__init__.py" || n == "__init__.pyi")
        })
    };
    if let Some(p) = accept(probe_python_module_candidate(&root.join(&rel))) {
        return Some(p);
    }
    if let Some(p) = accept(
        projected_python_module(module, root)
            .as_deref()
            .and_then(probe_python_module_candidate),
    ) {
        return Some(p);
    }
    for dir in current.parent().into_iter().flat_map(Path::ancestors) {
        if !dir.starts_with(root) {
            break;
        }
        if dir == root || is_python_package_dir(dir, &[".py"]) {
            continue;
        }
        if let Some(p) = accept(probe_python_module_candidate(&dir.join(&rel))) {
            return Some(p);
        }
    }
    None
}
pub fn resolve_python_namespace_dir(
    module: &str,
    current: &Path,
    root: &Path,
    level: usize,
) -> Option<PathBuf> {
    let namespace = |p: PathBuf| {
        if crate::inputs::is_dir(&p)
            && !is_python_package_dir(&p, &[".py"])
            && resolved(&p).starts_with(resolved(root))
        {
            Some(p)
        } else {
            None
        }
    };
    let rel = module.replace('.', "/");
    if level > 0 {
        let mut base = current.parent().unwrap_or(Path::new("."));
        for _ in 1..level {
            base = base.parent().unwrap_or(base);
        }
        return namespace(if module.is_empty() {
            base.to_path_buf()
        } else {
            base.join(rel)
        });
    }
    if module.is_empty() {
        return None;
    }
    if let Some(p) = namespace(root.join(&rel)) {
        return Some(p);
    }
    if let Some(p) = projected_python_module(module, root).and_then(&namespace) {
        return Some(p);
    }
    for dir in current.parent().into_iter().flat_map(Path::ancestors) {
        if !dir.starts_with(root) {
            break;
        }
        if dir == root || is_python_package_dir(dir, &[".py"]) {
            continue;
        }
        if let Some(p) = namespace(dir.join(&rel)) {
            return Some(p);
        }
    }
    None
}
/// What [`collect_python`] (and the cross-file import pass after it) reads
/// from one Python file's tree: its `from ... import ...` statements, the
/// calls in its top-level function bodies and the import pass's walk record.
/// A file's extraction keeps this when it parsed the file's own bytes, so
/// assembly does not parse the file again ([`python_syntax`]).
pub struct PythonSyntax {
    /// `(level, module, line, (imported, local) names)` per statement.
    imports: super::resolution_types::PythonImportFroms,
    uses: Vec<SymbolUseFact>,
    visit: super::resolution_types::PythonVisitFacts,
    /// The module-level `from` imports and the function-local import
    /// scopes, for the import bindings of direct calls (#5229).
    bindings: super::resolution_types::PythonImportSyntax,
    /// A package `__init__.py`'s `(line, local name)` of each `from` import
    /// that leaves the name bound once the module has run (Graphify
    /// 0.9.130, #6030); empty for any other file.
    reexports: std::collections::BTreeSet<(i64, String)>,
    /// For each statement of `bindings`' module-level `from` imports, whether
    /// each of its names is still bound to it once the module has run; empty
    /// for a relative import (Graphify 0.9.133, #6176).
    bound: Vec<Vec<bool>>,
}
/// What a Python file's direct calls bind through its imports (Graphify
/// 0.9.115, #5229): each module-level `from` import's local name, as
/// `(imported name, absolute module or "" when relative, resolved target
/// file)`, and the byte spans of the functions that import a name locally,
/// where the module-level binding is shadowed.
#[derive(Clone, Debug, Default)]
pub struct PythonImportBindings {
    pub path: PathBuf,
    pub imported: BTreeMap<String, (String, String, Option<PathBuf>)>,
    pub local_scopes: BTreeMap<String, Vec<(usize, usize)>>,
    /// The names bound by a module-level absolute `from` import of a module
    /// the scan does not hold, with that module (`python_unresolved_imports`,
    /// Graphify 0.9.133, #6176); empty for a file outside the scan root.
    pub unresolved: BTreeMap<String, String>,
}
/// The kind under which [`PythonSyntax`] is kept in the run cache.
pub const PYTHON_SYNTAX: &str = "python_syntax";
/// [`PythonSyntax`] as the AST cache stores it beside a file's record, so a
/// run that reads the record from the cache does not parse the file either.
/// The file's path is not stored (the entry's key already binds its bytes to
/// its relative path); the caller ids of `calls` derive from the file stem,
/// which is stored and must match the path the facts are used for.
#[derive(serde::Serialize, serde::Deserialize)]
struct StoredPythonSyntax {
    format: u32,
    stem: String,
    imports: super::resolution_types::PythonImportFroms,
    /// `(caller id, callee, line)` of each use (all `calls` from a call).
    calls: Vec<(String, String, i64)>,
    visit: super::resolution_types::PythonVisitFacts,
    bindings: super::resolution_types::PythonImportSyntax,
    reexports: std::collections::BTreeSet<(i64, String)>,
    bound: Vec<Vec<bool>>,
}
/// 4: package re-exports (Graphify 0.9.130, #6030); 5: every module-level
/// rebinding of a re-export counts (Graphify 0.9.132, #6079); 6: which
/// module-level imports stay bound (Graphify 0.9.133, #6176).
const STORED_PYTHON_SYNTAX_FORMAT: u32 = 6;
impl PythonSyntax {
    /// The bytes the AST cache keeps for these facts, recorded for `path`.
    pub fn encode(&self, path: &Path) -> Option<Vec<u8>> {
        serde_json::to_vec(&StoredPythonSyntax {
            format: STORED_PYTHON_SYNTAX_FORMAT,
            stem: file_stem(path),
            imports: self.imports.clone(),
            calls: self
                .uses
                .iter()
                .map(|u| (u.source_id.clone(), u.local_name.clone(), u.line))
                .collect(),
            visit: self.visit.clone(),
            bindings: self.bindings.clone(),
            reexports: self.reexports.clone(),
            bound: self.bound.clone(),
        })
        .ok()
    }
    /// Facts [`Self::encode`] stored, for `path`; `None` unless they were
    /// recorded for a path with the same stem in this format.
    pub fn decode(path: &Path, bytes: &[u8]) -> Option<Self> {
        let stored: StoredPythonSyntax = serde_json::from_slice(bytes).ok()?;
        if stored.format != STORED_PYTHON_SYNTAX_FORMAT || stored.stem != file_stem(path) {
            return None;
        }
        let uses = stored
            .calls
            .into_iter()
            .map(|(id, name, line)| {
                SymbolUseFact::new(
                    path.to_path_buf(),
                    id,
                    name,
                    "calls".into(),
                    "call".into(),
                    line,
                )
            })
            .collect();
        Some(PythonSyntax {
            imports: stored.imports,
            uses,
            visit: stored.visit,
            bindings: stored.bindings,
            reexports: stored.reexports,
            bound: stored.bound,
        })
    }
}
/// `_PYTHON_TARGET_GROUPS` (Graphify 0.9.132, #6079): the target shapes
/// whose plain names an assignment-like statement binds.
const PYTHON_TARGET_GROUPS: [&str; 10] = [
    "pattern_list",
    "tuple_pattern",
    "list_pattern",
    "list_splat_pattern",
    "tuple",
    "list",
    "expression_list",
    "parenthesized_expression",
    "list_splat",
    "as_pattern_target",
];
/// `_python_target_names`: the plain names a target binds (`a` and `b` in
/// `a, (b, x.y) = ...`); an attribute or subscript binds none.
pub(super) fn python_target_names(
    target: Option<tree_sitter::Node<'_>>,
    source: &[u8],
) -> Vec<String> {
    let mut names = vec![];
    let mut pending: Vec<tree_sitter::Node<'_>> = target.into_iter().collect();
    while let Some(node) = pending.pop() {
        if node.kind_name() == "identifier" {
            names.push(read_text(node, source));
        } else if PYTHON_TARGET_GROUPS.contains(&node.kind_name()) {
            pending.extend(named(node));
        }
    }
    names
}
/// `_python_module_bindings` (Graphify 0.9.130, #6030; every binding form
/// since 0.9.132, #6079): the module-level statements by each name they
/// bind, those in `if`/`try`/`for`/`with` blocks included: `def`, `class`,
/// imports, assignments (`=`, `+=`, `:=`), `for` and `with`/`except`
/// targets, `match` captures, `del` and `type` aliases. A bare annotation
/// (`x: int`) binds nothing; a lambda is its own scope.
fn python_module_bindings<'t>(
    root: tree_sitter::Node<'t>,
    source: &[u8],
) -> BTreeMap<String, Vec<tree_sitter::Node<'t>>> {
    let mut found: BTreeMap<String, Vec<tree_sitter::Node<'t>>> = BTreeMap::new();
    let mut bind = |names: Vec<String>, node: tree_sitter::Node<'t>| {
        for name in names {
            found.entry(name).or_default().push(node);
        }
    };
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind_name() {
            "function_definition" | "class_definition" => {
                if let Some(name) = node.child_by_field_name("name") {
                    bind(vec![read_text(name, source)], node);
                }
                continue;
            }
            // Its own scope, even for `:=`.
            "lambda" => continue,
            "assignment" if node.child_by_field_name("right").is_some() => bind(
                python_target_names(node.child_by_field_name("left"), source),
                node,
            ),
            "augmented_assignment" | "for_statement" | "type_alias_statement" => {
                let mut left = node.child_by_field_name("left");
                // `type helper = ...`, `type Pair[T] = ...`.
                if left.is_some_and(|l| l.kind_name() == "type") {
                    left = left.and_then(|l| named(l).first().copied());
                }
                if left.is_some_and(|l| l.kind_name() == "generic_type") {
                    left = left.and_then(|l| named(l).first().copied());
                }
                bind(python_target_names(left, source), node);
            }
            "named_expression" => bind(
                python_target_names(node.child_by_field_name("name"), source),
                node,
            ),
            "as_pattern_target" => bind(python_target_names(Some(node), source), node),
            "delete_statement" => bind(
                named(node)
                    .into_iter()
                    .flat_map(|c| python_target_names(Some(c), source))
                    .collect(),
                node,
            ),
            "import_statement" => {
                let mut cursor = node.walk();
                let imported = node
                    .children_by_field_name("name", &mut cursor)
                    .collect::<Vec<_>>();
                for imported in imported {
                    if let Some(alias) = imported.child_by_field_name("alias") {
                        bind(vec![read_text(alias, source)], node);
                    } else if let Some(first) = named(imported).first() {
                        // `import a.b` binds `a`.
                        bind(vec![read_text(*first, source)], node);
                    }
                }
            }
            "import_from_statement" => bind(
                python_imported_names(node, source)
                    .into_iter()
                    .map(|(_, local)| local)
                    .collect(),
                node,
            ),
            "case_clause" => bind(python_match_captures(node, source), node),
            _ => {}
        }
        stack.extend(children(node));
    }
    found
}
/// `_python_match_captures` (Graphify 0.9.132, #6079): the names a `case`
/// pattern binds (`case helper:`, `case [helper, *rest]:`, `case {"k":
/// helper}:`, `case Point(x=helper):`, `case ... as helper:`). A dotted
/// value, a class name and the wildcard `_` bind nothing.
fn python_match_captures(case_clause: tree_sitter::Node<'_>, source: &[u8]) -> Vec<String> {
    let mut names = vec![];
    let mut pending = named(case_clause)
        .into_iter()
        .filter(|c| c.kind_name() == "case_pattern")
        .collect::<Vec<_>>();
    while let Some(node) = pending.pop() {
        if node.kind_name() == "dotted_name" {
            if node.named_child_count() == 1 {
                names.push(read_text(node, source));
            }
            continue;
        }
        if matches!(node.kind_name(), "splat_pattern" | "as_pattern") {
            names.extend(
                named(node)
                    .into_iter()
                    .filter(|c| c.kind_name() == "identifier")
                    .map(|c| read_text(c, source)),
            );
        }
        let mut kids = named(node);
        if node.kind_name() == "class_pattern"
            && kids.first().is_some_and(|c| c.kind_name() == "dotted_name")
        {
            // The class being matched, not a capture.
            kids.remove(0);
        }
        pending.extend(kids);
    }
    names.retain(|n| n != "_");
    names
}
/// `_python_branches` (Graphify 0.9.132, #6079): for each `if` or `match`
/// around `node`, the id of the branch block it sits in, by the
/// statement's id (a `match` by its body).
fn python_branches(node: tree_sitter::Node<'_>) -> BTreeMap<usize, usize> {
    let mut branches = BTreeMap::new();
    let mut current = Some(node);
    while let Some(n) = current {
        let parent = n.parent();
        if n.kind_name() == "block"
            && let Some(p) = parent
        {
            match p.kind_name() {
                "if_statement" => {
                    branches.insert(p.id(), n.id());
                }
                "elif_clause" | "else_clause" => {
                    if let Some(grand) = p.parent().filter(|g| g.kind_name() == "if_statement") {
                        branches.insert(grand.id(), n.id());
                    }
                }
                "case_clause" => {
                    if let Some(grand) = p.parent() {
                        branches.insert(grand.id(), n.id());
                    }
                }
                _ => {}
            }
        }
        current = parent;
    }
    branches
}
/// `_python_import_stays_bound` (Graphify 0.9.130, #6030; 0.9.132,
/// #6079): whether import `node` is what leaves `name` bound once the
/// module has run. Not an import local to a function or class, nor one
/// under `TYPE_CHECKING`. Any later module-level binding of the name
/// rebinds it, except one under `TYPE_CHECKING`, one in an `except` clause
/// of the import's own `try` (the fallback for a failed import, and so is
/// an import in that clause), and an import in another branch of the same
/// `if` or `match`: only one runs, so both stay candidates.
fn python_import_stays_bound(
    node: tree_sitter::Node<'_>,
    name: &str,
    source: &[u8],
    bindings: &BTreeMap<String, Vec<tree_sitter::Node<'_>>>,
) -> bool {
    if super::engine_scope::python_under_type_checking(node, source) {
        return false;
    }
    let named_bindings = bindings.get(name).map(Vec::as_slice).unwrap_or(&[]);
    let mut fallbacks: Vec<(usize, usize)> = vec![];
    let mut scope = node.parent();
    let mut child = node;
    while let Some(s) = scope {
        if matches!(s.kind_name(), "function_definition" | "class_definition") {
            return false;
        }
        if s.kind_name() == "try_statement" {
            fallbacks.extend(
                children(s)
                    .into_iter()
                    .filter(|c| matches!(c.kind_name(), "except_clause" | "except_group_clause"))
                    .map(|c| (c.start_byte(), c.end_byte())),
            );
            // The fallback for an import in the `try` body, which runs first.
            if matches!(child.kind_name(), "except_clause" | "except_group_clause")
                && let Some(body) = s.child_by_field_name("body")
                && named_bindings.iter().any(|b| {
                    body.start_byte() <= b.start_byte() && b.start_byte() < body.end_byte()
                })
            {
                return false;
            }
        }
        child = s;
        scope = s.parent();
    }
    let branches = python_branches(node);
    let other_branch = |binding: &tree_sitter::Node<'_>| {
        matches!(
            binding.kind_name(),
            "import_statement" | "import_from_statement"
        ) && python_branches(*binding)
            .iter()
            .any(|(statement, block)| branches.get(statement).unwrap_or(block) != block)
    };
    !named_bindings.iter().any(|binding| {
        let start = binding.start_byte();
        start > node.start_byte()
            && !fallbacks.iter().any(|&(a, b)| a <= start && start < b)
            && !super::engine_scope::python_under_type_checking(*binding, source)
            && !other_branch(binding)
    })
}
/// The `(line, local name)` of each `from` import of a package
/// `__init__.py` that stays bound ([`python_import_stays_bound`]).
fn python_reexports(
    root: tree_sitter::Node<'_>,
    source: &[u8],
) -> std::collections::BTreeSet<(i64, String)> {
    let bindings = python_module_bindings(root, source);
    let mut out = std::collections::BTreeSet::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind_name() == "import_from_statement" {
            let line = (node.start_position().row + 1) as i64;
            for (_, local) in python_imported_names(node, source) {
                if python_import_stays_bound(node, &local, source, &bindings) {
                    out.insert((line, local));
                }
            }
            continue;
        }
        stack.extend(children(node));
    }
    out
}
/// [`PythonSyntax::bound`]: the module-level `from` imports in order.
fn python_bound_imports(root: tree_sitter::Node<'_>, source: &[u8]) -> Vec<Vec<bool>> {
    let mut bindings = None;
    named(root)
        .into_iter()
        .filter(|n| n.kind_name() == "import_from_statement")
        .filter_map(|node| Some((node, python_import_from_module(node, source)?.0)))
        .map(|(node, level)| {
            if level > 0 {
                return vec![];
            }
            let bindings = bindings.get_or_insert_with(|| python_module_bindings(root, source));
            python_imported_names(node, source)
                .iter()
                .map(|(_, local)| python_import_stays_bound(node, local, source, bindings))
                .collect()
        })
        .collect()
}
pub fn python_syntax(path: &Path, parsed: &super::engine_parser::Parsed) -> PythonSyntax {
    let (visit, imports, calls, bindings) = super::resolution_types::record_python_syntax_full(
        Some(path),
        parsed.tree.root_node(),
        &parsed.source,
    );
    let uses = calls
        .into_iter()
        .map(|(id, name, line)| {
            SymbolUseFact::new(
                path.to_path_buf(),
                id,
                name,
                "calls".into(),
                "call".into(),
                line,
            )
        })
        .collect();
    let reexports = if path.file_stem().is_some_and(|n| n == "__init__") {
        python_reexports(parsed.tree.root_node(), &parsed.source)
    } else {
        Default::default()
    };
    PythonSyntax {
        imports,
        uses,
        visit,
        bindings,
        reexports,
        bound: python_bound_imports(parsed.tree.root_node(), &parsed.source),
    }
}
/// The facts of every Python file, and each file's import bindings for its
/// direct calls (#5229), in path order.
pub fn collect_python(
    paths: &[PathBuf],
    root: &Path,
    f: &mut SymbolResolutionFacts,
    ambiguous: &AmbiguousModules,
) -> Vec<PythonImportBindings> {
    let paths = paths
        .iter()
        .filter(|p| effective_suffix(p) == ".py")
        .collect::<Vec<_>>();
    // Each file's facts depend only on its own tree and the filesystem, so
    // they are gathered in parallel and appended in path order: every file's
    // import facts first, then every file's uses, as the sequential passes did.
    // Module probes follow this thread's language overrides.
    let overrides = crate::rcfile::snapshot();
    let per_file = parse_cache::par_map(&paths, |path| {
        overrides.install();
        let path: &PathBuf = path;
        let mut part = SymbolResolutionFacts::default();
        // Taken before the syntax is taken or the file read.
        let generation = parse_cache::generation();
        // The file's extraction kept its syntax when it parsed the file this
        // run; otherwise (a cached extraction) it is parsed here.
        let kept = parse_cache::take_facts(PYTHON_SYNTAX, path)
            .and_then(|facts| facts.downcast::<PythonSyntax>().ok());
        let syntax = match kept {
            Some(syntax) => *syntax,
            None => {
                let Some(parsed) = parse_python_tree(path) else {
                    return (part, vec![], PythonImportBindings::default());
                };
                python_syntax(path, &parsed)
            }
        };
        let PythonSyntax {
            imports,
            uses,
            visit,
            bindings: (top_imports, local_imports),
            reexports,
            bound,
        } = syntax;
        let mut file_bindings = PythonImportBindings {
            path: path.clone(),
            ..Default::default()
        };
        for (local, start, end) in local_imports {
            file_bindings
                .local_scopes
                .entry(local)
                .or_default()
                .push((start, end));
        }
        let in_root = resolved(path).starts_with(resolved(root));
        // The submodule file `from package import name` binds, if any.
        let submodule = |package: &Path, imported: &str| {
            let sub = package.join(format!("{imported}.py"));
            let pkg = package.join(imported).join("__init__.py");
            if crate::inputs::is_file(&sub) {
                Some(sub)
            } else if crate::inputs::is_file(&pkg) {
                Some(pkg)
            } else {
                probe_declared_python_module_candidate(&package.join(imported))
            }
        };
        for (index, (level, module, names)) in top_imports.into_iter().enumerate() {
            if level == 0 && ambiguous.contains(&make_id([module.as_str()])) {
                continue;
            }
            let target = resolve_python_module_path(&module, path, root, level);
            let module = if level == 0 { module } else { String::new() };
            // A namespace package has no file, but its submodules do.
            let namespace = (in_root && target.is_none() && !module.is_empty())
                .then(|| resolve_python_namespace_dir(&module, path, root, 0))
                .flatten();
            for (at, (imported, local)) in names.into_iter().enumerate() {
                let stays = bound
                    .get(index)
                    .and_then(|names| names.get(at))
                    .copied()
                    .unwrap_or(false);
                let held = || {
                    namespace.as_deref().is_some_and(|package| {
                        submodule(package, &imported).is_some()
                            && !ambiguous
                                .contains(&make_id([format!("{module}.{imported}").as_str()]))
                    })
                };
                if in_root && target.is_none() && !module.is_empty() && stays && !held() {
                    file_bindings
                        .unresolved
                        .insert(local.clone(), module.clone());
                } else {
                    file_bindings.unresolved.remove(&local);
                }
                file_bindings
                    .imported
                    .insert(local, (imported, module.clone(), target.clone()));
            }
        }
        // What the later cross-file import pass reads from this tree, kept so
        // it does not parse the file again.
        parse_cache::keep_facts(
            super::resolution_types::PYTHON_VISIT_FACTS,
            path,
            Box::new(visit),
            generation,
        );
        for (level, module, line, names, scope) in imports {
            // `scope` names the enclosing top-level function body.
            let function_local = scope.is_some();
            if level == 0 && ambiguous.contains(&make_id([module.as_str()])) {
                continue;
            }
            let target = resolve_python_module_path(&module, path, root, level);
            let package = if let Some(t) = &target {
                if t.file_stem().is_some_and(|s| s == "__init__") && effective_suffix(t) == ".py" {
                    t.parent().map(Path::to_path_buf)
                } else {
                    None
                }
            } else {
                resolve_python_namespace_dir(&module, path, root, level)
            };
            if target.is_none() && package.is_none() {
                continue;
            }
            for (imported, local) in names {
                if let Some(sub) = package.as_deref().and_then(|p| submodule(p, &imported)) {
                    let imported_module = if module.is_empty() {
                        imported.clone()
                    } else {
                        format!("{module}.{imported}")
                    };
                    if level == 0 && ambiguous.contains(&make_id([imported_module.as_str()])) {
                        continue;
                    }
                    part.module_imports.push((path.clone(), sub, line, local));
                    continue;
                }
                if let Some(t) = &target {
                    part.imports.push(
                        SymbolImportFact::new(
                            path.clone(),
                            local.clone(),
                            t.clone(),
                            imported.clone(),
                            line,
                        )
                        .scoped(scope.clone())
                        .reexported(reexports.contains(&(line, local.clone()))),
                    );
                    // A function-local import in a package `__init__`
                    // binds only inside that function: no package
                    // re-export (Graphify 0.9.124, 12c1e9f9).
                    if path.file_stem().is_some_and(|n| n == "__init__") && !function_local {
                        part.exports.push(SymbolExportFact::reexport(
                            path.clone(),
                            local,
                            line,
                            None,
                            Some(t.clone()),
                            Some(imported),
                            false,
                        ));
                    }
                }
            }
        }
        (part, uses, file_bindings)
    });
    let mut parts = Vec::with_capacity(per_file.len());
    let mut uses = Vec::with_capacity(per_file.len());
    let mut bindings = Vec::with_capacity(per_file.len());
    for (part, used, bound) in per_file {
        parts.push(part);
        uses.push(used);
        bindings.push(bound);
    }
    f.module_imports
        .reserve_exact(parts.iter().map(|p| p.module_imports.len()).sum());
    f.imports
        .reserve_exact(parts.iter().map(|p| p.imports.len()).sum());
    f.exports
        .reserve_exact(parts.iter().map(|p| p.exports.len()).sum());
    for part in parts {
        f.module_imports.extend(part.module_imports);
        f.imports.extend(part.imports);
        f.exports.extend(part.exports);
    }
    f.uses.reserve_exact(uses.iter().map(Vec::len).sum());
    f.uses.extend(uses.into_iter().flatten());
    bindings
}

#[cfg(test)]
mod scan_root_tests {
    use super::*;

    #[test]
    fn nested_absolute_namespace_projects_onto_scan_root() {
        let temp = tempfile::tempdir().unwrap();
        let company = temp.path().join("Company");
        let apps = company.join("Apps");
        let team = apps.join("Team");
        std::fs::create_dir_all(team.join("lib")).unwrap();
        std::fs::write(company.join("__init__.py"), "").unwrap();
        std::fs::write(apps.join("__init__.py"), "").unwrap();
        std::fs::write(team.join("__init__.py"), "").unwrap();
        std::fs::write(team.join("app.py"), "").unwrap();
        std::fs::write(team.join("lib.py"), "").unwrap();
        std::fs::write(team.join("lib/mod.py"), "").unwrap();

        assert_eq!(
            scan_root_namespace(&team).as_deref(),
            Some("Company.Apps.Team")
        );
        assert_eq!(
            resolve_python_module_path("Company.Apps.Team.lib", &team.join("app.py"), &team, 0),
            Some(team.join("lib.py"))
        );
        assert_eq!(
            resolve_python_namespace_dir("Company.Apps.Team.lib", &team.join("app.py"), &team, 0),
            Some(team.join("lib"))
        );
        assert_eq!(
            resolve_python_module_path("Company.Apps.Other.lib", &team.join("app.py"), &team, 0),
            None
        );
        assert_eq!(scan_root_namespace(&company), None);
    }
}

#[cfg(all(test, unix))]
mod js_unit_tests {
    use super::*;

    /// Paths naming one file read their first pass from their own tree and
    /// their later passes from the tree parsed last, as sequential passes over
    /// one table of trees by file did, even when the paths' grammars differ.
    #[test]
    fn symlinked_paths_read_the_tree_parsed_last() {
        let temp = tempfile::tempdir().unwrap();
        let root = resolved(temp.path());
        let a = root.join("a.ts");
        let b = root.join("b.ts");
        let c = root.join("c.js");
        std::fs::write(
            &a,
            "import { Base, helper } from './b';\n\
             export * from './b';\n\
             export class Child extends Base {\n  field: Base;\n  run(p: Base): Base { return p }\n}\n\
             export function main() { helper(1); }\n",
        )
        .unwrap();
        std::fs::write(
            &b,
            "export class Base {}\nexport function helper(x) { return x }\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(&a, &c).unwrap();

        let tree = |p: &Path| parse_js_tree(p).unwrap();
        let (ta, tb, tc) = (tree(&a), tree(&b), tree(&c));
        // a.ts: its first pass from its own (TypeScript) tree, the later ones
        // from c.js's (JavaScript) tree, which was parsed last.
        let mut expected_a = JsFileFacts::new(&a);
        js_declarations_imports(
            &a,
            &ta,
            &walk(ta.tree.root_node()),
            &mut expected_a,
            &Default::default(),
        );
        let nodes_c = walk(tc.tree.root_node());
        js_exports(&a, &tc, &nodes_c, &mut expected_a);
        js_calls(&a, &tc, &mut expected_a, None);
        js_members(&a, &tc, &nodes_c, &mut expected_a);
        let mut expected = SymbolResolutionFacts::default();
        append_js_facts(
            vec![expected_a, js_file_facts(&b, &tb), js_file_facts(&c, &tc)],
            &mut expected,
        );
        // The grammars do differ here: a.ts's own tree has member types.
        let mut own = SymbolResolutionFacts::default();
        append_js_facts(vec![js_file_facts(&a, &ta)], &mut own);
        assert!(own.uses.len() > expected.uses.iter().filter(|u| u.file_path == a).count());

        let mut got = SymbolResolutionFacts::default();
        collect_js(&[a.clone(), b.clone(), c.clone()], &mut got);
        assert_eq!(got, expected);
        assert!(!got.imports.is_empty() && !got.star_exports.is_empty());
    }
}
