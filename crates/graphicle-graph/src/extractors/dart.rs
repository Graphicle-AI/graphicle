// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/dart.py
//! Native translation of Graphify's Dart and Flutter regex extractor.

#[derive(Clone, Copy)]
pub struct ReferencePattern<'a> {
    pub pattern: &'a Regex,
    pub relation: &'a str,
    pub context: &'a str,
    pub blacklist: &'a [&'a str],
}
use super::base::{file_stem, make_id};
use crate::{Result, fsutil, path_syntax, unicode15::WORD_RANGES};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path, sync::LazyLock};

const BASIC: &[&str] = &[
    "String", "int", "double", "bool", "num", "dynamic", "Object", "void",
];
const STATE: &[&str] = &["String", "List", "Map", "Set", "Future", "Stream", "Object"];
const VARIABLE: &[&str] = &[
    "String", "int", "double", "bool", "num", "dynamic", "Object", "List", "Map", "Set", "void",
];
const FLOW: &[&str] = &["if", "for", "while", "switch", "catch", "return"];
/// `_DART_NON_TYPE_WORDS` (Graphify 0.9.134, #6320): words that can never
/// name a type. Inside a function body a "type" spelled like one of these is
/// a statement (`return value;`, `await x;`), not a declaration.
#[rustfmt::skip]
const NON_TYPE_WORDS: &[&str] = &[
    "assert", "break", "case", "catch", "class", "const", "continue", "default", "do",
    "else", "enum", "extends", "false", "final", "finally", "for", "if", "in", "is",
    "new", "null", "rethrow", "return", "super", "switch", "this", "throw", "true",
    "try", "var", "void", "while", "with",
    "abstract", "as", "covariant", "deferred", "export", "extension", "external",
    "factory", "get", "implements", "import", "interface", "late", "library", "mixin",
    "operator", "part", "required", "set", "static", "typedef",
    "await", "yield",
];
fn trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}
fn trim_start(s: &str) -> &str {
    s.trim_start_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}
fn prefix(s: &str, count: usize) -> &str {
    &s[..s
        .char_indices()
        .nth(count)
        .map(|(i, _)| i)
        .unwrap_or(s.len())]
}
/// Python's `\w` as the inside of a bracketed class, for patterns that put it
/// in a class with other characters (`[\w.]`).
fn word_chars() -> String {
    WORD_RANGES
        .iter()
        .map(|(a, b)| format!(r"\u{{{a:x}}}-\u{{{b:x}}}"))
        .collect()
}
fn compile(pattern: &str) -> Regex {
    let word = format!(
        "[{}]",
        WORD_RANGES
            .iter()
            .map(|(a, b)| format!(r"\u{{{a:x}}}-\u{{{b:x}}}"))
            .collect::<String>()
    );
    let boundary = r"\b";
    Regex::new(
        &pattern
            .replace(r"[\s\S]", "(?s:.)")
            .replace(r"\b", boundary)
            .replace(r"\w", &word)
            .replace(r"\s", fsutil::PY_WHITESPACE),
    )
    .expect("verified static Dart expression")
}
// A directive may carry configurable URIs picking a platform library:
// `export 'x_stub.dart' if (dart.library.io) 'x_io.dart';` (Graphify e402b87).
// A string literal inside the condition is part of the test, not a URI.
const DIRECTIVE_QUOTED: &str = r#"(?:'[^']*'|"[^"]*")"#;
const DIRECTIVE_CONDITION: &str = concat!(
    r#"if\s*\(\s*[\w.]+\s*(?:==\s*"#,
    r#"(?:'[^']*'|"[^"]*")"#,
    r#"\s*)?\)\s*"#
);
fn directive(kind: &str) -> String {
    format!(
        r#"(?m)^\s*{kind}\s+(?:'([^'\n]+)'|"([^"\n]+)")(?P<branches>(?:\s*{DIRECTIVE_CONDITION}{DIRECTIVE_QUOTED})*)"#
    )
}
struct Patterns {
    comment: Regex,
    part: Regex,
    class: Regex,
    extends_or_on: Regex,
    on_more: Regex,
    with: Regex,
    implements: Regex,
    event: Regex,
    state: Regex,
    add: Regex,
    provider: Regex,
    widget: Regex,
    lookup: Regex,
    annotation: Regex,
    function_annotation: Regex,
    typedef: Regex,
    typedef_line: Regex,
    typedef_target: Regex,
    extension: Regex,
    variable: Regex,
    variable_modifier: Regex,
    identifier: Regex,
    method: Regex,
    route_path: Regex,
    route_const: Regex,
    route_object: Regex,
    import: Regex,
    export: Regex,
    import_branch: Regex,
    generic: Regex,
    decl_body: Regex,
    decl_prefix: Regex,
    expr_prefix: Regex,
    type_param_name: Regex,
    generic_declaration: Regex,
}
static P: LazyLock<Patterns> = LazyLock::new(|| Patterns {
    comment: compile(
        r#"\"\"\"(?:\\.|[\s\S])*?\"\"\"|'''(?:\\.|[\s\S])*?'''|\"(?:\\.|[^\"\\])*\"|'(?:\\.|[^'\\])*'|/\*[\s\S]*?\*/|//[^\n]*"#,
    ),
    part: compile(r#"(?m)^\s*part\s+of\s+['\"]([^'\"]+)['\"]"#),
    class: compile(
        r"(?m)^\s*(?:(?:abstract|sealed|base|interface|final|mixin)\s+)*(?:class|mixin|enum|extension\s+type)\s+(\w+)",
    ),
    extends_or_on: compile(r"^\s*(extends|on)\s+([a-zA-Z0-9_.]+)"),
    on_more: compile(r"^\s*,\s*([a-zA-Z0-9_.]+)"),
    with: compile(r"^\s*with\s+"),
    implements: compile(r"^\s*implements\s+"),
    event: compile(r"\bon<(\w+)>\s*\("),
    state: compile(r"\b(?:emit|yield)\s*\(?\s*(?:const\s+)?([A-Z]\w*)\b"),
    add: compile(r"\b(?:\w*[Bb]loc\w*|context\.read<\w+>\(\))\.add\(\s*(?:const\s+)?([A-Z]\w*)\b"),
    provider: compile(r"\bref\.(?:watch|read|listen)\s*\(\s*(\w+)\b"),
    widget: compile(
        r"\bBloc(?:Builder|Listener|Consumer|Provider|Selector)\s*<\s*([a-zA-Z0-9_]+)\b",
    ),
    lookup: compile(r"\b(?:read|watch|select|of)\s*<([a-zA-Z0-9_]+)>"),
    annotation: compile(r"@(\w+)(?:\([^)]*\))?"),
    function_annotation: compile(
        r"(?m)^\s*(?:factory\s+|static\s+|async\s+|external\s+|abstract\s+)?(?:\([^)]+\)|[a-zA-Z0-9_<>,.?]+)(?:\s+[a-zA-Z0-9_<>,.?]+){0,3}\s+(\w+)\s*\(",
    ),
    // `typedef Name<T> = <type>;`, whose type may be a function type with
    // parentheses, and the legacy `typedef int Compare(Object a, Object b);`
    // (0.9.93, #4582). Legacy typedefs are scanned linearly in `find_legacy_typedefs`.
    typedef: compile(r"(?m)^\s*typedef\s+(\w+)\s*(?:<([^>]+)>)?\s*=\s*([^;]+);"),
    // `_TYPEDEF_LINE.match(...)`: a match the typedef step declared.
    typedef_line: compile(r"^\s*typedef\b"),
    // `re.fullmatch(r"([\w.]+)\s*(?:<.*>)?\s*\??", target, re.DOTALL)`.
    typedef_target: compile(&format!(r"(?s)^([{}.]+)\s*(?:<.*>)?\s*\??\z", word_chars())),
    // The name, its generics and the space after them are one optional group,
    // so `extension on String` matches too (Graphify 0.9.96).
    extension: compile(r"(?m)^\s{0,4}extension\s+(?:(\w+)\s*(?:<[^>]+>)?\s+)?on\s+(\w+)"),
    variable: compile(
        r"(?m)^\s{0,2}(?:late\s+)?(?:(?:final|const|var)\s+)?(?:\([^)]+\)\s+|([a-zA-Z0-9_<>,.?]+(?:\s+[a-zA-Z0-9_<>,.?]+){0,3})\s+)?(?:(\w+)|(?:\w+\s*)?\(([^)]+)\))\s*(?:=|$|;)",
    ),
    variable_modifier: compile(r"^\s*(?:late|final|const|var)\b"),
    identifier: compile(r"^[a-zA-Z_]\w*$"),
    method: compile(
        r"(?m)^\s{0,2}(?:factory\s+|static\s+|async\s+|external\s+|abstract\s+)?(?:\([^)]+\)|[a-zA-Z0-9_<>,.?]+)(?:\s+[a-zA-Z0-9_<>,.?]+){0,3}\s+(\w+(?:\.\w+)?)\s*\(",
    ),
    route_path: compile(
        r#"\b(?:go|push|goNamed|pushNamed|replace|replaceNamed)\s*\(\s*(?:context\s*,\s*)?['\"]([a-zA-Z0-9_/?=&%-]+)['\"]"#,
    ),
    route_const: compile(
        r"\b(?:go|push|goNamed|pushNamed|replace|replaceNamed)\s*\(\s*(?:context\s*,\s*)?([A-Z][a-zA-Z0-9_]*\.[a-zA-Z0-9_]+)",
    ),
    route_object: compile(
        r"\b(?:push|replace)\s*\(\s*(?:context\s*,\s*)?.*?\b([A-Z]\w*(?:Route|Screen|Page))\b",
    ),
    import: compile(&directive("import")),
    export: compile(&directive("export")),
    import_branch: compile(&format!(
        r#"{DIRECTIVE_CONDITION}(?:'([^'\n]+)'|"([^"\n]+)")"#
    )),
    generic: compile(r"\b\w+<([a-zA-Z0-9_.]+(?:<[a-zA-Z0-9_.,\s<>]+>)?)\s*>\s*\("),
    // `_DART_DECL_BODY_RE`, `_DART_DECL_PREFIX_RE`, `_DART_EXPR_PREFIX_RE`
    // (Graphify 0.9.126): what tells a generic declaration from a call.
    decl_body: compile(r"^\s*(?:(?:async|sync)\*?\s*)?(?:\{|=>)"),
    decl_prefix: compile(r"(?:typedef|class|mixin|enum|extension\s+type)\s+$"),
    expr_prefix: compile(r"(?:\b(?:return|await|throw|yield|new|const|else)|[.=(\[,:?&|!+\-*/])$"),
    type_param_name: compile(r"^\s*(?:covariant\s+)?([A-Za-z_]\w*)"),
    // A generic function or method declaration `name<T>(`.
    generic_declaration: compile(r"\b\w+\s*<([^>\n;]+)>\s*\("),
});
fn captures<'a>(pattern: &Regex, text: &'a str) -> Result<Vec<regex::Captures<'a>>> {
    Ok(pattern
        .captures_iter(text)
        .inspect(|_| super::base::checkpoint())
        .collect())
}
fn find<'a>(pattern: &Regex, text: &'a str) -> Result<Option<regex::Captures<'a>>> {
    Ok(pattern.captures(text))
}

fn find_legacy_typedefs(src: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    let mut line_start = 0usize;
    for raw_line in src.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim_start_matches([' ', '\t']);
        let leading = line.len() - trimmed.len();
        if let Some(after_kw) = trimmed.strip_prefix("typedef")
            && after_kw.starts_with([' ', '\t'])
        {
            let rest_start = line_start + leading + "typedef".len();
            let rest = &src[rest_start..line_start + line.len()];
            let mut i = 0usize;
            let bytes = rest.as_bytes();
            let mut last_ident: Option<(&str, usize)> = None;
            while i < rest.len() {
                let b = bytes[i];
                if b == b'=' {
                    break;
                }
                if b == b'(' {
                    if let Some((name, abs_start)) = last_ident
                        && name != "Function"
                    {
                        out.push((name.to_string(), abs_start));
                        break;
                    }
                    let mut depth = 1usize;
                    i += 1;
                    while i < rest.len() && depth > 0 {
                        match bytes[i] {
                            b'(' => depth += 1,
                            b')' => depth -= 1,
                            _ => {}
                        }
                        i += 1;
                    }
                    last_ident = None;
                    continue;
                }
                if b == b'<' {
                    let mut depth = 1usize;
                    i += 1;
                    while i < rest.len() && depth > 0 {
                        match bytes[i] {
                            b'<' => depth += 1,
                            b'>' => depth -= 1,
                            _ => {}
                        }
                        i += 1;
                    }
                    continue;
                }
                let ch = rest[i..].chars().next().unwrap();
                if ch.is_alphanumeric() || ch == '_' {
                    let tok_start = i;
                    i += ch.len_utf8();
                    while i < rest.len() {
                        let next_ch = rest[i..].chars().next().unwrap();
                        if next_ch.is_alphanumeric() || next_ch == '_' {
                            i += next_ch.len_utf8();
                        } else {
                            break;
                        }
                    }
                    last_ident = Some((&rest[tok_start..i], rest_start + tok_start));
                } else {
                    i += ch.len_utf8();
                }
            }
        }
        line_start += raw_line.len();
    }
    out
}
pub fn clean_comments(source: &str) -> Result<String> {
    let mut clean = String::new();
    let mut last = 0;
    for capture in captures(&P.comment, source)? {
        let m = capture.get(0).unwrap();
        clean.push_str(&source[last..m.start()]);
        if m.as_str().starts_with('/') {
            clean.extend(std::iter::repeat_n(
                '\n',
                m.as_str().bytes().filter(|b| *b == b'\n').count(),
            ));
        } else {
            clean.push_str(m.as_str());
        }
        last = m.end();
    }
    clean.push_str(&source[last..]);
    Ok(clean)
}
/// `_consume_generic_args`: the `<...>` argument text at the start of
/// `text` (after whitespace) and what follows it; `(None, text)` without one
/// or without its closing `>`.
fn consume_generic_args(text: &str) -> (Option<&str>, &str) {
    if !trim(text).starts_with('<') {
        return (None, text);
    }
    let start = text.find('<').unwrap();
    let mut depth = 1;
    for (offset, c) in text[start + 1..].char_indices() {
        if c == '<' {
            depth += 1;
        } else if c == '>' {
            depth -= 1;
            if depth == 0 {
                let end = start + 1 + offset;
                return (Some(&text[start + 1..end]), &text[end + 1..]);
            }
        }
    }
    (None, text)
}
pub fn split_types(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut current = String::new();
    let mut depth = 0i64;
    for c in text.chars() {
        match c {
            '<' => {
                depth += 1;
                current.push(c);
            }
            '>' => {
                depth -= 1;
                current.push(c);
            }
            ',' if depth == 0 => {
                out.push(trim(&current).to_string());
                current.clear();
            }
            _ => current.push(c),
        }
    }
    if !current.is_empty() {
        out.push(trim(&current).into());
    }
    out.retain(|s| !s.is_empty());
    out
}
pub fn matching_brace(text: &str, start: usize) -> usize {
    let Some(first) = text
        .get(start..)
        .and_then(|s| s.find('{'))
        .map(|p| p + start)
    else {
        return text.len();
    };
    let mut count = 1i64;
    let mut double = false;
    let mut single = false;
    let mut escape = false;
    let mut pos = first + 1;
    while pos < text.len() {
        let c = text[pos..].chars().next().unwrap();
        let next = pos + c.len_utf8();
        if escape {
            escape = false;
            pos = next;
            continue;
        }
        if c == '\\' {
            escape = true;
            pos = next;
            continue;
        }
        let triple = if !single && text[pos..].starts_with("\"\"\"") {
            Some("\"\"\"")
        } else if !double && text[pos..].starts_with("'''") {
            Some("'''")
        } else {
            None
        };
        if let Some(delimiter) = triple {
            pos += 3;
            pos = text[pos..]
                .find(delimiter)
                .map(|p| pos + p + 3)
                .unwrap_or(text.len());
            continue;
        }
        if c == '"' && !single {
            double = !double;
        } else if c == '\'' && !double {
            single = !single;
        } else if !single && !double {
            if c == '{' {
                count += 1;
            } else if c == '}' {
                count -= 1;
                if count == 0 {
                    return next;
                }
            }
        }
        pos = next;
    }
    text.len()
}
fn name_char(c: char) -> bool {
    c == '$' || crate::ids::python_word(c)
}
/// `_dart_string_end` (Graphify 0.9.134, #6320): the offset just past the
/// string literal whose opening quote is at `start`. Follows raw and
/// triple-quoted strings, escapes, and `${...}` interpolations with strings
/// nested inside them; a one-line string left open ends at the newline. The
/// open strings and interpolations are kept in a list, not on the call stack.
fn string_end(text: &str, start: usize) -> usize {
    enum Open {
        Text { quote: u8, triple: bool, raw: bool },
        Interpolation { depth: usize },
    }
    let bytes = text.as_bytes();
    let literal = |at: usize| {
        let quote = bytes[at];
        let triple = bytes.len() >= at + 3 && bytes[at..at + 3].iter().all(|b| *b == quote);
        let raw = at > 0
            && bytes[at - 1] == b'r'
            && !text[..at - 1].chars().next_back().is_some_and(name_char);
        (
            at + if triple { 3 } else { 1 },
            Open::Text { quote, triple, raw },
        )
    };
    let (mut i, first) = literal(start);
    let mut open = vec![first];
    while let Some(top) = open.last_mut() {
        let Some(&byte) = bytes.get(i) else {
            return bytes.len();
        };
        match top {
            Open::Text { quote, triple, raw } => {
                if byte == b'\\' {
                    i += 1;
                    if !*raw {
                        i += text[i..].chars().next().map_or(1, char::len_utf8);
                    }
                } else if byte == *quote
                    && (!*triple
                        || (bytes.len() >= i + 3 && bytes[i..i + 3].iter().all(|b| b == quote)))
                {
                    i += if *triple { 3 } else { 1 };
                    open.pop();
                } else if byte == b'\n' && !*triple {
                    open.pop();
                } else if byte == b'$' && !*raw && bytes.get(i + 1) == Some(&b'{') {
                    i += 2;
                    open.push(Open::Interpolation { depth: 1 });
                } else {
                    i += 1;
                }
            }
            Open::Interpolation { depth } => match byte {
                b'\'' | b'"' => {
                    let (next, inner) = literal(i);
                    i = next;
                    open.push(inner);
                }
                b'{' => {
                    *depth += 1;
                    i += 1;
                }
                b'}' => {
                    *depth -= 1;
                    i += 1;
                    if *depth == 0 {
                        open.pop();
                    }
                }
                _ => i += 1,
            },
        }
    }
    i.min(bytes.len())
}
/// `_dart_code_without_strings`: `text` with every string literal blanked to
/// spaces, offsets unchanged.
fn without_strings(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    while let Some(quote) = text[last..].find(['\'', '"']) {
        let start = last + quote;
        let end = string_end(text, start);
        out.push_str(&text[last..start]);
        out.extend(std::iter::repeat_n(' ', end - start));
        last = end;
    }
    out.push_str(&text[last..]);
    out
}
/// `_DART_TYPE_BODY_HEADER_RE`: whether the text between the previous `;`,
/// `{` or `}` and a `{` declares a class, mixin, enum or extension. The
/// modifiers before the word do not change the answer, so they are not read.
fn type_body_header(header: &str) -> bool {
    ["class", "mixin", "enum", "extension"].iter().any(|word| {
        header.match_indices(word).any(|(at, _)| {
            if header[..at].chars().next_back().is_some_and(name_char) {
                return false;
            }
            let rest = &header[at + word.len()..];
            let name = trim_start(rest);
            let next = name.chars().next();
            (name.len() < rest.len() && next.is_some_and(name_char))
                || (*word == "extension" && next == Some('<'))
        })
    })
}
/// `_dart_function_body_spans` (Graphify 0.9.134, #6320): the sorted spans of
/// the outermost blocks that are not type bodies. The variable and function
/// passes record a declaration only at file top level or directly inside a
/// type body; the body of a top-level function sits at two spaces, so their
/// indentation limit cannot tell on its own. A `{` inside parentheses or
/// brackets belongs to the surrounding declaration. When braces, parentheses
/// or brackets do not balance, no span is returned and the passes keep their
/// indentation limit alone.
fn function_body_spans(text: &str) -> Vec<(usize, usize)> {
    let code = without_strings(text);
    let mut spans = vec![];
    // One entry per open brace: (type body, open parentheses outside it).
    let mut stack: Vec<(bool, usize)> = vec![];
    let (mut non_type_open, mut span_start, mut boundary, mut parens) = (0usize, 0, 0, 0usize);
    for (i, byte) in code.bytes().enumerate() {
        match byte {
            b'(' | b'[' => parens += 1,
            b')' | b']' => {
                if parens == 0 {
                    return vec![];
                }
                parens -= 1;
            }
            b';' => boundary = i + 1,
            b'{' => {
                let is_type =
                    parens == 0 && non_type_open == 0 && type_body_header(&code[boundary..i]);
                if !is_type {
                    if non_type_open == 0 {
                        span_start = i;
                    }
                    non_type_open += 1;
                }
                stack.push((is_type, parens));
                if parens == 0 {
                    boundary = i + 1;
                }
                parens = 0;
            }
            b'}' => {
                if parens != 0 {
                    return vec![];
                }
                let Some((is_type, outside)) = stack.pop() else {
                    return vec![];
                };
                parens = outside;
                if !is_type {
                    non_type_open -= 1;
                    if non_type_open == 0 {
                        spans.push((span_start, i + 1));
                    }
                }
                if parens == 0 {
                    boundary = i + 1;
                }
            }
            _ => {}
        }
    }
    if stack.is_empty() && parens == 0 {
        spans
    } else {
        vec![]
    }
}
/// `_in_dart_function_body`: whether `offset` falls inside one of the spans.
fn in_function_body(spans: &[(usize, usize)], offset: usize) -> bool {
    let after = spans.partition_point(|(start, _)| *start <= offset);
    after > 0 && spans[after - 1].0 < offset && offset < spans[after - 1].1
}
fn skip_group(text: &str, open: char, close: char) -> &str {
    if !trim_start(text).starts_with(open) {
        return text;
    }
    let start = text.find(open).unwrap();
    let mut depth = 1;
    let mut end = text.len();
    for (offset, c) in text[start + open.len_utf8()..].char_indices() {
        if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
        }
        if depth == 0 {
            end = start + open.len_utf8() + offset + c.len_utf8();
            break;
        }
    }
    &text[end..]
}
/// `_parse_dart_type_params` (Graphify 0.9.126): the parameter names
/// declared in the text inside `<...>`.
fn parse_type_params(raw: &str) -> Result<HashSet<String>> {
    let mut names = HashSet::new();
    if raw.is_empty() {
        return Ok(names);
    }
    let mut parts = vec![];
    let mut current = String::new();
    let (mut angle, mut paren) = (0usize, 0usize);
    for c in raw.chars() {
        match c {
            '<' => angle += 1,
            '>' if angle > 0 => angle -= 1,
            '(' => paren += 1,
            ')' if paren > 0 => paren -= 1,
            ',' if angle == 0 && paren == 0 => {
                parts.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    if !current.is_empty() {
        parts.push(current);
    }
    for part in parts {
        if let Some(m) = find(&P.type_param_name, &part)? {
            names.insert(m.get(1).unwrap().as_str().to_string());
        }
    }
    Ok(names)
}
/// `_find_matching_paren`: the offset just after the `)` matching the `(`
/// at `open`, skipping quoted text; None when unmatched.
fn matching_paren(text: &str, open: usize) -> Option<usize> {
    let mut depth = 0i64;
    let (mut double, mut single, mut escape) = (false, false, false);
    for (i, c) in text.get(open..)?.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        match c {
            '\\' => escape = true,
            '"' if !single => double = !double,
            '\'' if !double => single = !single,
            _ if !double && !single => {
                if c == '(' {
                    depth += 1;
                } else if c == ')' {
                    depth -= 1;
                    if depth == 0 {
                        return Some(open + i + 1);
                    }
                }
            }
            _ => {}
        }
    }
    None
}
fn trim_end(s: &str) -> &str {
    s.trim_end_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}
/// `_is_dart_generic_declaration` (Graphify 0.9.126): whether the match
/// `name<TypeArgs>(` spanning `start..end` (ending at its `(`) starts a
/// declaration rather than an invocation.
fn is_generic_declaration(text: &str, start: usize, end: usize) -> Result<bool> {
    let line_start = text[..start].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let prefix = &text[line_start..start];
    if find(&P.decl_prefix, prefix)?.is_some() {
        return Ok(true);
    }
    if trim_end(prefix).ends_with('.') {
        return Ok(false);
    }
    let Some(after) = matching_paren(text, end - 1) else {
        return Ok(false);
    };
    let tail = &text[after..];
    if find(&P.decl_body, tail)?.is_some() {
        return Ok(true);
    }
    let stripped = trim(prefix);
    Ok(trim_start(tail).starts_with(';')
        && !stripped.is_empty()
        && find(&P.expr_prefix, stripped)?.is_none())
}
struct Output<'a> {
    src: &'a str,
    path: String,
    stem: String,
    file_id: String,
    nodes: Vec<Value>,
    edges: Vec<Value>,
    defined: HashSet<String>,
    /// Declared generic type parameters and the byte span they are in
    /// scope over (Graphify 0.9.126).
    type_param_spans: Vec<(usize, usize, HashSet<String>)>,
    /// The function bodies of the file, whose statements declare nothing
    /// (Graphify 0.9.134).
    body_spans: Vec<(usize, usize)>,
}
impl Output<'_> {
    /// `_active_type_params`: the type parameters in scope at `offset`.
    fn active_type_params(&self, offset: usize) -> HashSet<String> {
        let mut active = HashSet::new();
        for (start, end, names) in &self.type_param_spans {
            if *start <= offset && offset < *end {
                active.extend(names.iter().cloned());
            }
        }
        active
    }
    /// Spans of generic function, method and extension-type declarations,
    /// found before the variable step so later steps skip their parameters.
    fn generic_declaration_spans(&mut self) -> Result<()> {
        let src = self.src;
        for m in captures(&P.generic_declaration, src)? {
            let whole = m.get(0).unwrap();
            if !is_generic_declaration(src, whole.start(), whole.end())? {
                continue;
            }
            let names = parse_type_params(m.get(1).unwrap().as_str())?;
            if names.is_empty() {
                continue;
            }
            let Some(after) = matching_paren(src, whole.end() - 1) else {
                continue;
            };
            let block = find(&P.decl_body, &src[after..])?
                .is_some_and(|t| t.get(0).unwrap().as_str().ends_with('{'));
            let end = if block {
                matching_brace(src, after)
            } else {
                src[after..]
                    .find(';')
                    .map(|i| after + i + 1)
                    .unwrap_or(src.len())
            };
            self.type_param_spans.push((whole.start(), end, names));
        }
        Ok(())
    }
    fn line(&self, offset: usize) -> usize {
        self.src[..offset].bytes().filter(|b| *b == b'\n').count() + 1
    }
    fn node(
        &mut self,
        id: &str,
        label: &str,
        typ: &str,
        source: Option<&str>,
        line: Option<usize>,
    ) {
        if self.defined.insert(id.into()) {
            self.nodes.push(json!({"id":id,"label":label,"file_type":typ,"source_file":source,"source_location":line.filter(|n|*n>0).map(|n|format!("L{n}"))}));
        }
    }
    fn edge(
        &mut self,
        source: &str,
        target: &str,
        relation: &str,
        context: Option<&str>,
        line: usize,
    ) {
        let mut edge = json!({"source":source,"target":target,"relation":relation,"confidence":"EXTRACTED","confidence_score":1.0,"source_file":self.path,"source_location":format!("L{line}"),"weight":1.0});
        if let Some(context) = context.filter(|s| !s.is_empty()) {
            edge["context"] = json!(context);
        }
        self.edges.push(edge);
    }
    fn declaration(&mut self, name: &str, line: usize) -> String {
        let id = make_id([self.stem.as_str(), name]);
        self.declare(id, name, line)
    }
    fn declare(&mut self, id: String, name: &str, line: usize) -> String {
        self.node(&id, name, "code", Some(&self.path.clone()), Some(line));
        self.edge(&self.file_id.clone(), &id, "defines", None, line);
        id
    }
    fn reference(
        &mut self,
        owner: &str,
        name: &str,
        relation: &str,
        context: Option<&str>,
        line: usize,
    ) {
        let id = make_id([name]);
        self.node(&id, name, "code", None, None);
        self.edge(owner, &id, relation, context, line);
    }
    fn pattern_refs(
        &mut self,
        context: ReferencePattern<'_>,
        body: &str,
        base: usize,
        owner: &str,
        skip: &HashSet<String>,
    ) -> Result<()> {
        let ReferencePattern {
            pattern,
            relation,
            context,
            blacklist,
        } = context;

        for m in captures(pattern, body)? {
            let name = m.get(1).unwrap();
            if !blacklist.contains(&name.as_str()) && !skip.contains(name.as_str()) {
                self.reference(
                    owner,
                    name.as_str(),
                    relation,
                    Some(context),
                    self.line(base + name.start()),
                );
            }
        }
        Ok(())
    }
    fn body<'a>(&self, src: &'a str, start: usize, arrow: bool) -> Option<(usize, &'a str)> {
        let brace = src[start..].find('{').map(|n| start + n)?;
        if src[start..].find(';').is_some_and(|n| start + n < brace)
            || (arrow && src[start..].find("=>").is_some_and(|n| start + n < brace))
        {
            return None;
        }
        Some((brace, &src[brace..matching_brace(src, start)]))
    }
    fn classes(&mut self) -> Result<()> {
        let src = self.src;
        for m in captures(&P.class, src)? {
            let name = m.get(1).unwrap();
            let line = self.line(name.start());
            let owner = self.declaration(name.as_str(), line);
            let rest = prefix(&src[m.get(0).unwrap().end()..], 500);
            // The class's own generic parameters are in scope over its
            // header and body (Graphify 0.9.126).
            let class_params = match consume_generic_args(rest) {
                (Some(params), _) => parse_type_params(params)?,
                (None, _) => HashSet::new(),
            };
            let rest = skip_group(skip_group(rest, '<', '>'), '(', ')');
            let end = rest
                .find('{')
                .or_else(|| rest.find(';'))
                .unwrap_or(rest.len());
            let mut header = &rest[..end];
            let mut mixins = vec![];
            let mut interfaces = vec![];
            // A mixin's `on` clause may list several superclass constraints
            // (`mixin Foo on A, B {}`); `extends` names one (Graphify 0.9.100).
            let mut bases: Vec<(&str, Option<&str>)> = vec![];
            if let Some(m) = find(&P.extends_or_on, header)? {
                let is_on = m.get(1).unwrap().as_str() == "on";
                let base = m.get(2).unwrap().as_str();
                let (generics, after) = consume_generic_args(&header[m.get(0).unwrap().end()..]);
                header = after;
                bases.push((base, generics));
                while is_on && let Some(more) = find(&P.on_more, header)? {
                    let base = more.get(1).unwrap().as_str();
                    let (generics, after) =
                        consume_generic_args(&header[more.get(0).unwrap().end()..]);
                    header = after;
                    bases.push((base, generics));
                }
            }
            if let Some(m) = find(&P.with, header)? {
                let rest = &header[m.get(0).unwrap().end()..];
                let mixin = if let Some(i) = rest.find("implements") {
                    header = &rest[i..];
                    &rest[..i]
                } else {
                    header = "";
                    rest
                };
                mixins = split_types(mixin);
            }
            if let Some(m) = find(&P.implements, header)? {
                interfaces = split_types(&header[m.get(0).unwrap().end()..]);
            }
            for (base, generics) in bases.into_iter().filter(|(b, _)| !b.is_empty()) {
                self.reference(&owner, base, "inherits", None, line);
                if let Some(generics) = generics.filter(|s| !s.is_empty()) {
                    for generic in split_types(generics) {
                        let name = trim(generic.split('<').next().unwrap());
                        if !name.is_empty()
                            && !BASIC.contains(&name)
                            && !class_params.contains(name)
                        {
                            self.reference(&owner, name, "references", None, line);
                        }
                    }
                }
            }
            for (types, relation) in [(mixins, "mixes_in"), (interfaces, "implements")] {
                for typ in types {
                    self.reference(
                        &owner,
                        trim(typ.split('<').next().unwrap()),
                        relation,
                        None,
                        line,
                    );
                }
            }
            if let Some((offset, body)) = self.body(src, m.get(0).unwrap().start(), false) {
                if !class_params.is_empty() {
                    self.type_param_spans
                        .push((offset, offset + body.len(), class_params.clone()));
                }
                let none = HashSet::new();
                for (pattern, relation, context, blacklist) in [
                    (&P.event, "calls", "bloc_event", &[][..]),
                    (&P.state, "calls", "emit_state", STATE),
                    (&P.add, "calls", "bloc_add_event", STATE),
                    (&P.provider, "references", "riverpod_reference", &[][..]),
                    (&P.widget, "references", "bloc_widget_binding", BASIC),
                    (&P.lookup, "references", "bloc_lookup", BASIC),
                ] {
                    self.pattern_refs(
                        ReferencePattern {
                            pattern,
                            relation,
                            context,
                            blacklist,
                        },
                        body,
                        offset,
                        &owner,
                        if context == "bloc_lookup" {
                            &class_params
                        } else {
                            &none
                        },
                    )?;
                }
            }
        }
        Ok(())
    }
    fn annotations(&mut self) -> Result<()> {
        let src = self.src;
        for annotation in captures(&P.annotation, src)? {
            let name = annotation.get(1).unwrap().as_str();
            if [
                "override",
                "deprecated",
                "required",
                "protected",
                "mustCallSuper",
            ]
            .contains(&name)
            {
                continue;
            }
            let between = prefix(&src[annotation.get(0).unwrap().end()..], 300);
            let class = find(&P.class, between)?;
            let function = find(&P.function_annotation, between)?;
            let class_first = match (&class, &function) {
                (Some(c), Some(f)) => c.get(0).unwrap().start() < f.get(0).unwrap().start(),
                (Some(_), None) => true,
                _ => false,
            };
            let target = if class_first {
                class.as_ref()
            } else {
                function.as_ref()
            };
            let Some(target) = target else {
                continue;
            };
            let target = target.get(1).unwrap().as_str();
            let id = make_id([self.stem.as_str(), target]);
            if id.is_empty() || target.is_empty() {
                continue;
            }
            let end = class
                .as_ref()
                .map(|m| m.get(0).unwrap().start())
                .unwrap_or(between.len())
                .min(
                    function
                        .as_ref()
                        .map(|m| m.get(0).unwrap().start())
                        .unwrap_or(between.len()),
                );
            if between[..end].contains([';', '}', '{']) {
                continue;
            }
            let line = self.line(annotation.get(1).unwrap().start());
            let aid = make_id(["annotation", name.to_lowercase().as_str()]);
            self.node(&aid, &format!("@{name}"), "concept", None, None);
            self.edge(&id, &aid, "configures", None, line);
            if name.to_lowercase() == "riverpod" {
                let provider = if class_first {
                    let first = target.chars().next().unwrap();
                    format!(
                        "{}{}Provider",
                        first.to_lowercase(),
                        &target[first.len_utf8()..]
                    )
                } else {
                    format!("{target}Provider")
                };
                let pid = make_id([provider.as_str()]);
                self.node(
                    &pid,
                    &provider,
                    "concept",
                    Some(&self.path.clone()),
                    Some(line),
                );
                self.edge(&id, &pid, "defines", Some("riverpod_provider"), line);
            }
        }
        Ok(())
    }
    fn types_and_variables(&mut self) -> Result<()> {
        let src = self.src;
        // 2.5 Typedefs: every alias is a node of this file; only an alias of a
        // plain named type references it (a function type's leading name is
        // its return type). Most files declare none: one substring test skips
        // both scans.
        if src.contains("typedef") {
            for m in captures(&P.typedef, src)? {
                let name = m.get(1).unwrap();
                let line = self.line(name.start());
                if self
                    .defined
                    .contains(&make_id([self.stem.as_str(), name.as_str()]))
                {
                    continue;
                }
                let id = self.declaration(name.as_str(), line);
                let params = parse_type_params(m.get(2).map_or("", |g| g.as_str()))?;
                let target = trim(m.get(3).unwrap().as_str());
                let Some(named) = P.typedef_target.captures(target) else {
                    continue;
                };
                let typ = named.get(1).unwrap().as_str().rsplit('.').next().unwrap();
                if !typ.is_empty()
                    && !VARIABLE.contains(&typ)
                    && typ != "Function"
                    && !params.contains(typ)
                {
                    self.reference(&id, typ, "references", Some("typedef"), line);
                }
            }
            for (name, offset) in find_legacy_typedefs(src) {
                let line = self.line(offset);
                if self.defined.contains(&make_id([self.stem.as_str(), &name])) {
                    continue;
                }
                self.declaration(&name, line);
            }
        }
        for m in captures(&P.extension, src)? {
            let target = m.get(2).unwrap();
            let line = self.line(target.start());
            let name = m
                .get(1)
                .map(|n| n.as_str().to_string())
                .unwrap_or_else(|| format!("{}_anonymous_extension", self.stem));
            let label = m
                .get(1)
                .map(|n| n.as_str().to_string())
                .unwrap_or_else(|| format!("Extension on {}", target.as_str()));
            let id = make_id([self.stem.as_str(), name.as_str()]);
            self.node(&id, &label, "code", Some(&self.path.clone()), Some(line));
            self.edge(&self.file_id.clone(), &id, "defines", None, line);
            self.reference(&id, target.as_str(), "extends", None, line);
        }
        self.generic_declaration_spans()?;
        self.body_spans = function_body_spans(src);
        for m in captures(&P.variable, src)? {
            let typ = m.get(1).map(|s| s.as_str());
            if find(&P.variable_modifier, m.get(0).unwrap().as_str())?.is_none()
                && typ.is_none_or(|t| t.is_empty())
            {
                continue;
            }
            // Declared as an alias in 2.5 (0.9.93, #4582).
            if find(&P.typedef_line, m.get(0).unwrap().as_str())?.is_some() {
                continue;
            }
            if let Some(name) = m.get(2).filter(|s| !s.as_str().is_empty()) {
                if FLOW.contains(&name.as_str()) {
                    continue;
                }
                // A local of a function body is not a declaration of the file. A
                // typed local still shows that the file uses the type, unless
                // the "type" is a word no type can be named (#6320).
                let in_body = in_function_body(&self.body_spans, name.start());
                if in_body {
                    let word = typ.map_or("", |t| {
                        trim(t.split('<').next().unwrap().rsplit('.').next().unwrap())
                            .trim_end_matches('?')
                    });
                    if !word.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_' || c == '$')
                        || !word.chars().all(name_char)
                        || NON_TYPE_WORDS.contains(&word)
                    {
                        continue;
                    }
                }
                let line = self.line(name.start());
                if !in_body {
                    self.declaration(name.as_str(), line);
                }
                if let Some(typ) = typ.filter(|s| !s.is_empty() && !VARIABLE.contains(s)) {
                    let typ = trim(typ.split('<').next().unwrap().rsplit('.').next().unwrap());
                    if self
                        .active_type_params(m.get(1).unwrap().start())
                        .contains(typ)
                    {
                        continue;
                    }
                    self.reference(
                        &self.file_id.clone(),
                        typ,
                        "references",
                        Some("variable_type"),
                        line,
                    );
                }
            } else if let Some(names) = m.get(3).filter(|s| !s.as_str().is_empty()) {
                if in_function_body(&self.body_spans, names.start()) {
                    continue;
                }
                let line = self.line(names.start());
                for name in names
                    .as_str()
                    .split(',')
                    .map(trim)
                    .filter(|n| !n.is_empty())
                {
                    let name = trim(name.rsplit(':').next().unwrap());
                    if find(&P.identifier, name)?.is_some()
                        && !name.starts_with(|c: char| c.is_ascii_uppercase())
                        && !FLOW.contains(&name)
                    {
                        self.declaration(name, line);
                    }
                }
            }
        }
        Ok(())
    }
    fn methods(&mut self) -> Result<()> {
        let src = self.src;
        let mut matches = vec![];
        for m in captures(&P.method, src)? {
            // A legacy alias, declared in 2.5 (0.9.93, #4582).
            if find(&P.typedef_line, m.get(0).unwrap().as_str())?.is_some() {
                continue;
            }
            // A statement, such as `return f(x);` (#6320).
            if in_function_body(&self.body_spans, m.get(1).unwrap().start()) {
                continue;
            }
            let name = m.get(1).unwrap().as_str().rsplit('.').next().unwrap();
            if FLOW.contains(&name)
                || ["void", "dynamic", "final", "const", "get", "set"].contains(&name)
                || name.starts_with(|c: char| c.is_ascii_uppercase())
            {
                continue;
            }
            matches.push(m);
        }
        // A function's id is the file stem plus its name, so the private
        // `_dispose()` and `dispose()` of one file minted one id: grouped and
        // salted by the shared rule (Graphify 0.9.109). A `_UpperCamel` name
        // is a private type caught in a constructor call and joins no group.
        let mut groups: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
            Default::default();
        for m in &matches {
            let name = m.get(1).unwrap().as_str().rsplit('.').next().unwrap();
            let private_type = name
                .trim_start_matches('_')
                .starts_with(|c: char| c.is_ascii_uppercase())
                && name.starts_with('_');
            if !crate::ids::normalize_id(name).is_empty() && !private_type {
                groups
                    .entry(make_id([self.stem.as_str(), name]))
                    .or_default()
                    .insert(name.to_string());
            }
        }
        groups.retain(|_, names| names.len() >= 2);
        for m in matches {
            let raw = m.get(1).unwrap();
            let name = raw.as_str().rsplit('.').next().unwrap();
            let id = super::engine_types::python_underscore_salted_nid(
                &make_id([self.stem.as_str(), name]),
                name,
                &groups,
            );
            let owner = self.declare(id, name, self.line(raw.start()));
            if let Some((offset, body)) = self.body(src, m.get(0).unwrap().start(), true) {
                let body_params = self.active_type_params(offset);
                let none = HashSet::new();
                for (pattern, relation, context, blacklist) in [
                    (&P.provider, "references", "riverpod_reference", &[][..]),
                    (&P.add, "calls", "bloc_add_event", STATE),
                    (&P.lookup, "references", "bloc_lookup", BASIC),
                ] {
                    self.pattern_refs(
                        ReferencePattern {
                            pattern,
                            relation,
                            context,
                            blacklist,
                        },
                        body,
                        offset,
                        &owner,
                        if context == "bloc_lookup" {
                            &body_params
                        } else {
                            &none
                        },
                    )?;
                }
                for (pattern, context) in [
                    (&P.route_path, "route_path"),
                    (&P.route_const, "route_const"),
                    (&P.route_object, "route_object"),
                ] {
                    for m in captures(pattern, body)? {
                        let name = m.get(1).unwrap();
                        let name_text = name.as_str();
                        let line = self.line(offset + name.start());
                        let (id, label, typ) = match context {
                            "route_path" => (
                                make_id([
                                    "route",
                                    name_text.replace(['/', '?', '=', '&'], "_").as_str(),
                                ]),
                                format!("Route {name_text}"),
                                "concept",
                            ),
                            "route_const" => (
                                make_id(["route", name_text.replace('.', "_").as_str()]),
                                name_text.into(),
                                "concept",
                            ),
                            _ => (make_id([name_text]), name_text.into(), "code"),
                        };
                        self.node(&id, &label, typ, None, None);
                        self.edge(&owner, &id, "navigates", Some(context), line);
                    }
                }
            }
        }
        Ok(())
    }
    fn imports_and_lookups(&mut self) -> Result<()> {
        let src = self.src;
        for (pattern, relation) in [(&P.import, "imports"), (&P.export, "exports")] {
            for m in captures(pattern, src)? {
                let uri = m.get(1).or_else(|| m.get(2)).unwrap();
                let mut uris = vec![(uri.as_str(), uri.start(), None)];
                if let Some(branches) = m.name("branches") {
                    for branch in captures(&P.import_branch, branches.as_str())? {
                        let uri = branch.get(1).or_else(|| branch.get(2)).unwrap();
                        uris.push((
                            uri.as_str(),
                            branches.start() + uri.start(),
                            Some("conditional_uri"),
                        ));
                    }
                }
                for (name, offset, context) in uris {
                    self.reference(
                        &self.file_id.clone(),
                        name,
                        relation,
                        context,
                        self.line(offset),
                    );
                }
            }
        }
        for m in captures(&P.generic, src)? {
            let whole = m.get(0).unwrap();
            if is_generic_declaration(src, whole.start(), whole.end())? {
                continue;
            }
            let raw = m.get(1).unwrap();
            let typ = trim(raw.as_str().rsplit('.').next().unwrap());
            let clean = trim(typ.split('<').next().unwrap());
            if !VARIABLE.contains(&clean)
                && !["Future", "Stream"].contains(&clean)
                && !self.active_type_params(raw.start()).contains(clean)
            {
                self.reference(
                    &self.file_id.clone(),
                    clean,
                    "references",
                    Some("type_lookup"),
                    self.line(raw.start()),
                );
            }
        }
        Ok(())
    }
}
pub fn extract_dart(path: &Path) -> Result<Value> {
    let source = match super::base::read_source_text(path, true) {
        Ok(s) => s,
        Err(_) => return Ok(json!({"error":format!("cannot read {}",fsutil::path_string(path))})),
    };
    let clean = clean_comments(&source)?;
    let mut stem = file_stem(path);
    let path_text = fsutil::path_string(path);
    let mut file_id = make_id([path_text.as_str()]);
    let mut part = false;
    let mut part_of_line = 0;
    if let Some(m) = find(&P.part, &clean)? {
        let reference = m.get(1).unwrap();
        let parent = reference.as_str();
        if parent.ends_with(".dart")
            && let Ok(parent) =
                fsutil::resolve_missing(&path.parent().unwrap_or(Path::new(".")).join(parent))
            && crate::inputs::exists(&parent)
        {
            stem = file_stem(&parent);
            file_id = make_id([fsutil::path_string(&parent).as_str()]);
            part = true;
            part_of_line = clean[..reference.start()].matches('\n').count() + 1;
        }
    }
    // Every scanned file keeps its own node (Graphify 1dcac12). A part file's
    // symbols still belong to its library (`file_id`); the part's node is
    // linked from the library and to those symbols after extraction.
    let own_id = make_id([path_text.as_str()]);
    let parts = path_syntax::posix_parts(&path_text);
    let nodes = vec![
        json!({"id":own_id,"label":path_syntax::posix_name(&parts),"file_type":"code","source_file":path_text,"source_location":null}),
    ];
    let mut out = Output {
        src: &clean,
        path: path_text,
        stem,
        file_id,
        nodes,
        edges: vec![],
        defined: HashSet::new(),
        type_param_spans: vec![],
        body_spans: vec![],
    };
    out.classes()?;
    out.annotations()?;
    out.types_and_variables()?;
    out.methods()?;
    out.imports_and_lookups()?;
    if part {
        // The library includes this part; the part physically contains the
        // declarations the library defines from it, ids unchanged.
        let contained = out
            .edges
            .iter()
            .filter(|e| e["source"] == out.file_id.as_str() && e["relation"] == "defines")
            .map(|e| {
                let mut edge = e.clone();
                edge["source"] = json!(own_id);
                edge["relation"] = json!("contains");
                edge
            })
            .collect::<Vec<_>>();
        let library = out.file_id.clone();
        out.edge(&library, &own_id, "includes", None, part_of_line);
        out.edges.extend(contained);
    }
    Ok(json!({"nodes":out.nodes,"edges":out.edges}))
}
