// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extract.py
//! C++ initializers and argument lists that conditional directives break
//! (Graphify 0.9.106: c848ea2a, 81ade8f8, 53cc9278).
//!
//! When `#if` / `#else` arms split an initializer or argument list, the file
//! is parsed again once per branch view: the directives and the branches not
//! chosen are blanked byte for byte, so every offset and line stays. No
//! define is evaluated, no include is read, no preprocessor runs and no
//! configuration combination is enumerated. At most 128 conditional groups
//! and 32 branch views are tried; malformed, still-invalid, conflicting,
//! unattributable or over-budget input keeps the original parse errors.
//! The file node records the original errors, the branch ranges and the
//! coverage (`metadata.cpp_conditional_recovery`); guarded records carry
//! `metadata.cpp_conditions`, and the file range map also reaches the edges
//! resolvers create later ([`stamp_condition_provenance`]). This is branch-
//! wise syntax coverage, not proof that the branches execute together.
use super::base::make_id;
use crate::resolver_registry::Rec;
use regex::bytes::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::LazyLock;

static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?m-u)//(?:\\\r?\n|[^\r\n])*|/\*[\s\S]*?(?:\*/|\z)"#,
        r#"|\b[0-9](?:[A-Za-z_0-9.]|'[A-Za-z_0-9])*"#,
        r#"|(?:u8|u|U|L)?R"([^ ()\\\t\v\f\r\n]{0,16})\("#,
        r#"|"(?:\\[\s\S]|[^"\\])*"|'(?:\\[\s\S]|[^'\\])*'"#,
        r#"|^[ \t\v\f]*#[ \t]*([A-Za-z_][A-Za-z_0-9]*)(?:\\\r?\n|[^\r\n])*"#,
    ))
    .unwrap()
});
static COMMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?-u)/\*[\s\S]*?\*/|//[^\r\n]*").unwrap());
static DIRECTIVE_HEAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?-u)\A#[ \t]*[A-Za-z_]+").unwrap());
static IDENTIFIER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?-u)\A[A-Za-z_][A-Za-z_0-9]*\z").unwrap());
static CODE_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?-u)[A-Za-z_][A-Za-z_0-9]*|[^\s]").unwrap());
static BRACE_OWNER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?-u)\A(?:[A-Za-z_][A-Za-z_0-9]*|>|\])\z").unwrap());
static TYPE_HEAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?-u)\b(?:namespace|class|struct|enum|union|extern)\b").unwrap());
static OPENING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?-u)#[ \t]*(?:if|ifdef|ifndef|elif)\b").unwrap());
static ELIF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u)(#[ \t]*)elif\b").unwrap());
static LOCATION: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\AL(\d+)").unwrap());

const GROUP_LIMIT: usize = 128;
const VARIANT_LIMIT: usize = 32;

/// One lexical token: the match, the conditional word of a directive, and
/// where scanning resumes (past a raw string's closing delimiter).
struct Token {
    start: usize,
    end: usize,
    resume: usize,
    word: Option<(usize, usize)>,
}

/// `_cpp_conditional_tokens`: comments, numbers, strings and directive lines.
fn tokens(source: &[u8]) -> Vec<Token> {
    let mut out = vec![];
    let mut pos = 0;
    while let Some(c) = TOKEN.captures_at(source, pos) {
        super::base::checkpoint();
        let m = c.get(0).unwrap();
        pos = m.end();
        if let Some(delimiter) = c.get(1) {
            let mut needle = b")".to_vec();
            needle.extend_from_slice(delimiter.as_bytes());
            needle.push(b'"');
            pos = match find(source, &needle, pos) {
                Some(end) => end + delimiter.len() + 2,
                None => source.len(),
            };
        }
        out.push(Token {
            start: m.start(),
            end: m.end(),
            resume: pos,
            word: c.get(2).map(|w| (w.start(), w.end())),
        });
        if m.is_empty() && pos == m.end() {
            pos += 1;
        }
    }
    out
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| i + from)
}

/// Python's `bytes.strip()`.
fn strip(bytes: &[u8]) -> &[u8] {
    let ws = |b: &u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
    let start = bytes.iter().position(|b| !ws(b)).unwrap_or(bytes.len());
    let end = bytes.iter().rposition(|b| !ws(b)).map_or(start, |i| i + 1);
    &bytes[start..end.max(start)]
}

fn lines_before(source: &[u8], end: usize) -> usize {
    source[..end].iter().filter(|b| **b == b'\n').count()
}

/// One conditional group: its record (as upstream keeps it) and the facts
/// recovery reads.
struct Group {
    record: Map<String, Value>,
    branches: Vec<Map<String, Value>>,
    directives: Vec<(usize, usize)>,
    parent: Option<(usize, usize)>,
    has_else: bool,
    line: usize,
    start_byte: usize,
}

impl Group {
    /// The group as coverage lists it (without its directive spans).
    fn coverage(&self, recovered: bool) -> Value {
        let mut out = Map::new();
        out.insert("line".into(), json!(self.line));
        out.insert("start_byte".into(), json!(self.start_byte));
        out.insert(
            "branches".into(),
            Value::Array(self.branches.iter().cloned().map(Value::Object).collect()),
        );
        for (k, v) in &self.record {
            out.insert(k.clone(), v.clone());
        }
        out.insert("recovered".into(), json!(recovered));
        Value::Object(out)
    }
    fn branch_lines(&self, index: usize) -> (i64, i64) {
        let b = &self.branches[index];
        (
            b["start_line"].as_i64().unwrap_or(i64::MAX),
            b["end_line"].as_i64().unwrap_or(i64::MIN),
        )
    }
    fn branch_bytes(&self, index: usize) -> (usize, usize) {
        let b = &self.branches[index];
        (
            b["start_byte"].as_u64().unwrap_or(0) as usize,
            b["end_byte"].as_u64().unwrap_or(0) as usize,
        )
    }
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Python's `(?:\\[\s\S]|[^q\\])*q` from `from`: the end past the closing
/// quote, or None.
fn quoted_end(text: &[u8], from: usize, quote: u8) -> Option<usize> {
    let mut j = from;
    while j < text.len() {
        match text[j] {
            b'\\' if j + 1 < text.len() => j += 2,
            b'\\' => return None,
            b if b == quote => return Some(j + 1),
            _ => j += 1,
        }
    }
    None
}

/// Length of an optional `u8|u|U|L` encoding prefix at `i` followed by
/// `next` (tried in upstream's alternation order).
fn prefixed(text: &[u8], i: usize, next: &[u8]) -> Option<usize> {
    for p in [b"u8".as_slice(), b"u", b"U", b"L", b""] {
        let rest = &text[i..];
        if rest.starts_with(p) && rest[p.len()..].starts_with(next) {
            return Some(p.len());
        }
    }
    None
}

/// `_CPP_DIRECTIVE_COMMENT_RE.finditer(text)`: raw strings, strings,
/// numbers, chars, line comments and closed block comments, as
/// `(start, end, is_block_comment)`.
fn directive_comment_tokens(text: &[u8]) -> Vec<(usize, usize, bool)> {
    let mut out = vec![];
    let mut i = 0;
    while i < text.len() {
        let mut found: Option<(usize, bool)> = None;
        // Raw string: (?:u8|u|U|L)?R"delim( ... )delim"
        if let Some(p) = prefixed(text, i, b"R\"") {
            let open = i + p + 2;
            let delim_len = text[open..]
                .iter()
                .take_while(|b| !b" ()\\\t\x0b\x0c\r\n".contains(b))
                .count();
            if delim_len <= 16 && text.get(open + delim_len) == Some(&b'(') {
                let delim = &text[open..open + delim_len];
                let mut close = b")".to_vec();
                close.extend_from_slice(delim);
                close.push(b'"');
                if let Some(at) = find(text, &close, open + delim_len + 1) {
                    found = Some((at + close.len(), false));
                }
            }
        }
        if found.is_none()
            && let Some(p) = prefixed(text, i, b"\"")
            && let Some(end) = quoted_end(text, i + p + 1, b'"')
        {
            found = Some((end, false));
        }
        if found.is_none() && text[i].is_ascii_digit() && (i == 0 || !is_word(text[i - 1])) {
            let mut j = i + 1;
            loop {
                match text.get(j) {
                    Some(b) if b.is_ascii_alphanumeric() || *b == b'_' || *b == b'.' => j += 1,
                    Some(b'\'') if text.get(j + 1).is_some_and(|b| is_word(*b)) => j += 2,
                    _ => break,
                }
            }
            found = Some((j, false));
        }
        if found.is_none()
            && let Some(p) = prefixed(text, i, b"'")
            && let Some(end) = quoted_end(text, i + p + 1, b'\'')
        {
            found = Some((end, false));
        }
        if found.is_none() && text[i..].starts_with(b"//") {
            let mut j = i + 2;
            while j < text.len() {
                if text[j] == b'\\' && text[j + 1..].starts_with(b"\n") {
                    j += 2;
                } else if text[j] == b'\\' && text[j + 1..].starts_with(b"\r\n") {
                    j += 3;
                } else if matches!(text[j], b'\r' | b'\n') {
                    break;
                } else {
                    j += 1;
                }
            }
            found = Some((j, false));
        }
        if found.is_none()
            && text[i..].starts_with(b"/*")
            && let Some(at) = find(text, b"*/", i + 2)
        {
            found = Some((at + 2, true));
        }
        match found {
            Some((end, comment)) => {
                out.push((i, end, comment));
                i = end;
            }
            None => i += 1,
        }
    }
    out
}

fn after_splice(source: &[u8], start: usize) -> bool {
    let before = &source[start.saturating_sub(3)..start];
    before.ends_with(b"\\\n") || before.ends_with(b"\\\r\n")
}

/// `_normalize_cpp_directive_comments` (Graphify 0.9.122, 57100ed1, #5551):
/// closed block comments inside `#define` directive spans become spaces,
/// keeping CR/LF and line-splice backslashes, so tree-sitter-cpp does not
/// end the define at the comment. None when nothing changed.
pub fn normalize_directive_comments(source: &[u8]) -> Option<Vec<u8>> {
    find(source, b"/*", 0)?;
    let mut out: Option<Vec<u8>> = None;
    for token in tokens(source) {
        let Some((ws, we)) = token.word else { continue };
        if &source[ws..we] != b"define" || after_splice(source, token.start) {
            continue;
        }
        let text = &source[token.start..token.end];
        if find(text, b"/*", 0).is_none() {
            continue;
        }
        for (s, e, comment) in directive_comment_tokens(text) {
            if !comment {
                continue;
            }
            let buf = out.get_or_insert_with(|| source.to_vec());
            let comment = &text[s..e];
            for (k, b) in comment.iter().enumerate() {
                let keep = matches!(b, b'\r' | b'\n')
                    || (*b == b'\\'
                        && (comment[k + 1..].starts_with(b"\n")
                            || comment[k + 1..].starts_with(b"\r\n")));
                if !keep {
                    buf[token.start + s + k] = b' ';
                }
            }
        }
    }
    out
}

/// `_cpp_comment_and_literal_spans` (Graphify 0.9.123, d48507c9, #5581):
/// sorted, merged spans of comments and string, char and raw-string
/// literals. Directive lines contribute their own comments and literals;
/// a block comment opened on a directive line runs to its close; a quote
/// that crosses an unspliced newline is not a literal.
pub fn comment_and_literal_spans(source: &[u8]) -> Vec<(usize, usize)> {
    let mut spans = vec![];
    let mut pos = 0;
    while pos <= source.len() {
        super::base::checkpoint();
        let Some(c) = TOKEN.captures_at(source, pos) else {
            break;
        };
        let m = c.get(0).unwrap();
        pos = m.end();
        let text = m.as_bytes();
        if let Some(delimiter) = c.get(1) {
            let mut needle = b")".to_vec();
            needle.extend_from_slice(delimiter.as_bytes());
            needle.push(b'"');
            pos = match find(source, &needle, pos) {
                Some(end) => end + delimiter.len() + 2,
                None => source.len(),
            };
            spans.push((m.start(), pos));
        } else if c.get(2).is_some() {
            let start = m.start();
            let mut own = vec![];
            for (s, e, _) in directive_comment_tokens(text) {
                if text[s].is_ascii_digit() {
                    continue;
                }
                own.push((s, e));
                spans.push((start + s, start + e));
            }
            let mut at = find(text, b"/*", 0);
            while let Some(i) = at {
                if !own.iter().any(|(s, e)| *s <= i && i < *e) {
                    let open = start + i;
                    let end = find(source, b"*/", open + 2).map_or(source.len(), |c| c + 2);
                    spans.push((open, end));
                    break;
                }
                at = find(text, b"/*", i + 2);
            }
        } else if !text.first().is_some_and(u8::is_ascii_digit) {
            if matches!(text.first(), Some(b'"' | b'\'')) && crosses_unspliced_newline(text) {
                pos = m.start() + 1;
            } else {
                spans.push((m.start(), pos));
            }
        }
        if m.is_empty() && pos == m.end() {
            pos += 1;
        }
    }
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = vec![];
    for (s, e) in spans {
        match merged.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }
    merged
}

/// Any `\r\n|\r|\n` in a quoted token that is a bare CR, at the start, or
/// not preceded by a backslash.
fn crosses_unspliced_newline(text: &[u8]) -> bool {
    let mut i = 0;
    while i < text.len() {
        match text[i] {
            b'\r' if text.get(i + 1) == Some(&b'\n') => {
                if i == 0 || text[i - 1] != b'\\' {
                    return true;
                }
                i += 2;
            }
            b'\r' => return true,
            b'\n' => {
                if i == 0 || text[i - 1] != b'\\' {
                    return true;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    false
}

/// `_cpp_conditional_groups`: conditional ranges only; no macro is
/// evaluated and no include opened.
fn groups(source: &[u8]) -> (Vec<Group>, Option<&'static str>) {
    let mut groups: Vec<Group> = vec![];
    let mut stack: Vec<usize> = vec![];
    for token in tokens(source) {
        let before = &source[token.start.saturating_sub(3)..token.start];
        if before.ends_with(b"\\\n") || before.ends_with(b"\\\r\n") {
            continue; // A physical line after a splice is no directive line.
        }
        let Some((ws, we)) = token.word else {
            continue;
        };
        let word = &source[ws..we];
        if !matches!(
            word,
            b"if" | b"ifdef" | b"ifndef" | b"elif" | b"else" | b"endif"
        ) {
            continue;
        }
        let text = strip(&source[token.start..token.end]);
        let argument = COMMENT.replace_all(text, &b""[..]);
        let argument = DIRECTIVE_HEAD.replace(&argument, &b""[..]);
        let argument = strip(&argument);
        if (matches!(word, b"if" | b"elif") && argument.is_empty())
            || (matches!(word, b"ifdef" | b"ifndef") && !IDENTIFIER.is_match(argument))
            || (matches!(word, b"else" | b"endif") && !argument.is_empty())
        {
            return (groups, Some("malformed conditional directive"));
        }
        let line = lines_before(source, token.start) + 1;
        let mut branch = Map::new();
        branch.insert(
            "directive".into(),
            json!(String::from_utf8_lossy(text).into_owned()),
        );
        branch.insert("directive_line".into(), json!(line));
        branch.insert("start_byte".into(), json!(token.end));
        branch.insert(
            "start_line".into(),
            json!(lines_before(source, token.end) + 2),
        );
        if matches!(word, b"if" | b"ifdef" | b"ifndef") {
            if groups.len() >= GROUP_LIMIT {
                return (groups, Some("conditional-group limit exceeded"));
            }
            let mut record = Map::new();
            let parent = stack.last().map(|&p| (p, groups[p].branches.len() - 1));
            if let Some((p, b)) = parent {
                record.insert("parent".into(), json!(p));
                record.insert("parent_branch".into(), json!(b));
            }
            groups.push(Group {
                record,
                branches: vec![branch],
                directives: vec![(token.start, token.end)],
                parent,
                has_else: false,
                line,
                start_byte: token.start,
            });
            stack.push(groups.len() - 1);
            continue;
        }
        let Some(&top) = stack.last() else {
            return (groups, Some("unbalanced conditional directives"));
        };
        let group = &mut groups[top];
        if group.has_else && word != b"endif" {
            return (groups, Some("conditional branch after else"));
        }
        let previous = group.branches.last_mut().unwrap();
        previous.insert("end_byte".into(), json!(token.start));
        previous.insert("end_line".into(), json!(line as i64 - 1));
        group.directives.push((token.start, token.end));
        if matches!(word, b"elif" | b"else") {
            group.branches.push(branch);
            group.has_else = word == b"else";
        } else {
            if !group.has_else {
                let mut implicit = Map::new();
                implicit.insert("directive".into(), json!("#else (implicit)"));
                implicit.insert("directive_line".into(), json!(line));
                implicit.insert("start_byte".into(), json!(token.start));
                implicit.insert("end_byte".into(), json!(token.start));
                implicit.insert("start_line".into(), json!(line));
                implicit.insert("end_line".into(), json!(line as i64 - 1));
                implicit.insert("implicit".into(), json!(true));
                group.branches.push(implicit);
            }
            group.record.insert("end_byte".into(), json!(token.end));
            stack.pop();
        }
    }
    let problem = (!stack.is_empty()).then_some("unbalanced conditional directives");
    (groups, problem)
}

/// `_cpp_expression_conditional_groups`: the groups that open inside an
/// expression bracket, found lexically; the recovered trees confirm them.
fn expression_groups(source: &[u8], groups: &[Group]) -> BTreeSet<usize> {
    let mut code = source.to_vec();
    for token in tokens(source) {
        for b in &mut code[token.start..token.resume] {
            if !matches!(*b, b'\r' | b'\n') {
                *b = b' ';
            }
        }
    }
    let mut found = CODE_TOKEN.find_iter(&code).peekable();
    let mut stack: Vec<(u8, bool)> = vec![];
    let mut previous: Vec<u8> = vec![];
    let mut statement = 0;
    let mut selected = BTreeSet::new();
    for (index, group) in groups.iter().enumerate() {
        while let Some(token) = found.next_if(|t| t.start() < group.start_byte) {
            let value = token.as_bytes();
            match value {
                b"(" | b"[" | b"{" => {
                    let mut expression = value == b"(";
                    if value == b"{" {
                        let prefix = &code[statement..token.start()];
                        let inside = stack.last().is_some_and(|s| s.1);
                        expression = matches!(previous.as_slice(), b"=" | b"return" | b"co_return")
                            || (matches!(previous.as_slice(), b"," | b"{") && inside)
                            || (BRACE_OWNER.is_match(&previous)
                                && !matches!(previous.as_slice(), b"else" | b"try" | b"do")
                                && !TYPE_HEAD.is_match(prefix));
                        statement = token.end();
                    }
                    stack.push((value[0], expression));
                }
                b")" | b"]" | b"}" => {
                    stack.pop();
                    if value == b"}" {
                        statement = token.end();
                    }
                }
                b";" => statement = token.end(),
                _ => {}
            }
            previous = value.to_vec();
        }
        if stack.last().is_some_and(|s| s.1)
            || group.parent.is_some_and(|(p, _)| selected.contains(&p))
        {
            selected.insert(index);
        }
    }
    selected
}

/// `json.dumps(record, sort_keys=True)`: an identity for a record whose
/// keys may be in any order.
fn canonical(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let ordered = map
                    .iter()
                    .map(|(k, v)| (k.clone(), sorted(v)))
                    .collect::<BTreeMap<_, _>>();
                Value::Object(ordered.into_iter().collect())
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    serde_json::to_string(&sorted(value)).unwrap_or_default()
}

fn cpp_language() -> tree_sitter::Language {
    tree_sitter_cpp::LANGUAGE.into()
}

fn has_error(source: &[u8]) -> bool {
    let mut parser = tree_sitter::Parser::new();
    if parser.set_language(&cpp_language()).is_err() {
        return true;
    }
    super::base::parse(&mut parser, source).is_none_or(|tree| tree.root_node().has_error())
}

/// One branch view: the selected groups' directives and every branch not
/// chosen blanked to spaces, line breaks kept, so offsets and lines stay.
fn branch_view(
    source: &[u8],
    groups: &[Group],
    selected: &BTreeSet<usize>,
    choice: &[usize],
) -> Vec<u8> {
    let mut view = source.to_vec();
    let mut blank = |start: usize, end: usize| {
        let end = end.min(source.len());
        for b in &mut view[start.min(end)..end] {
            if !matches!(*b, b'\r' | b'\n') {
                *b = b' ';
            }
        }
    };
    for &index in selected {
        let group = &groups[index];
        for &(start, end) in &group.directives {
            blank(start, end);
        }
        for branch in 0..group.branches.len() {
            if branch != choice[index] {
                let (start, end) = group.branch_bytes(branch);
                blank(start, end);
            }
        }
    }
    view
}

const KEYS: [&str; 3] = ["nodes", "edges", "raw_calls"];

/// `_recover_cpp_conditional_initializers`: `original` when it parsed, else
/// the union of the branch views, or `original` with the reason recovery
/// declined on its file node.
pub fn recover(path: &Path, source: &[u8], original: Value) -> Value {
    if !crate::build::truthy(&original["parse_errors"]) {
        return original;
    }
    let (groups, problem) = groups(source);
    if groups.is_empty() && problem.is_none() {
        return original;
    }
    let mut coverage = json!({"schema": 1, "status": "unrecovered",
        "coverage": "branch-wise syntax", "conditions_evaluated": false,
        "combinations_enumerated": false, "recovered_from": original["parse_errors"]});
    let file_id = make_id([path.to_string_lossy().as_ref()]);
    let annotate = |mut result: Value, coverage: &Value| {
        if let Some(file) = result["nodes"]
            .as_array_mut()
            .and_then(|nodes| nodes.iter_mut().find(|n| n["id"] == file_id.as_str()))
        {
            if !file["metadata"].is_object() {
                file["metadata"] = json!({});
            }
            file["metadata"]["cpp_conditional_recovery"] = coverage.clone();
        }
        result
    };
    macro_rules! decline {
        ($reason:expr) => {{
            coverage["reason"] = json!($reason);
            return annotate(original, &coverage);
        }};
    }
    if let Some(problem) = problem {
        decline!(problem);
    }
    let selected = expression_groups(source, &groups);
    if selected.is_empty() {
        return original;
    }
    coverage["groups"] = groups
        .iter()
        .enumerate()
        .map(|(i, g)| g.coverage(selected.contains(&i)))
        .collect();
    let mut choices: Vec<Vec<usize>> = vec![vec![0; groups.len()]];
    for &index in &selected {
        for branch in 0..groups[index].branches.len() {
            let mut choice = choices[0].clone();
            choice[index] = branch;
            let mut current = index;
            while let Some((parent, parent_branch)) = groups[current].parent {
                choice[parent] = parent_branch;
                current = parent;
            }
            if !choices.contains(&choice) {
                choices.push(choice);
            }
            if choices.len() > VARIANT_LIMIT {
                decline!("branch-view limit exceeded");
            }
        }
    }
    coverage["variant_count"] = json!(choices.len());
    let active = |index: usize, choice: &[usize]| {
        let mut current = index;
        while let Some((parent, parent_branch)) = groups[current].parent {
            if selected.contains(&parent) && choice[parent] != parent_branch {
                return false;
            }
            current = parent;
        }
        true
    };
    coverage["views"] = choices
        .iter()
        .map(|choice| {
            selected
                .iter()
                .filter(|&&i| active(i, choice))
                .map(|&i| json!({"group_line": groups[i].line, "branch": choice[i]}))
                .collect::<Vec<_>>()
        })
        .collect();
    for &index in &selected {
        let directives = &groups[index].directives;
        for &(start, end) in &directives[..directives.len() - 1] {
            let head = &source[start..end];
            if OPENING.is_match(head) {
                let mut head = ELIF.replace(head, &b"${1}if"[..]).into_owned();
                head.extend_from_slice(b"\n#endif\n");
                if has_error(&head) {
                    decline!("malformed conditional expression");
                }
            }
        }
    }
    let Ok(config) = super::engine_config::config("CPP") else {
        return original;
    };
    let mut merged: Option<Map<String, Value>> = None;
    let mut seen: BTreeMap<&str, BTreeMap<String, u64>> =
        KEYS.iter().map(|k| (*k, BTreeMap::new())).collect();
    let mut node_ids: BTreeMap<String, Value> = BTreeMap::new();
    for (view_index, choice) in choices.iter().enumerate() {
        let view = branch_view(source, &groups, &selected, choice);
        let mut parser = tree_sitter::Parser::new();
        if parser.set_language(&cpp_language()).is_err() {
            return original;
        }
        let Some(tree) = crate::extractors::base::parse_or_decline(&mut parser, &view) else {
            decline!("a branch view still has parse errors");
        };
        let root = tree.root_node();
        if root.has_error() {
            decline!("a branch view still has parse errors");
        }
        for &index in &selected {
            if !active(index, choice) {
                continue;
            }
            let start = groups[index].start_byte;
            let mut node = root.descendant_for_byte_range(start, start);
            while let Some(n) = node.filter(|n| {
                !matches!(
                    n.kind(),
                    "initializer_list" | "argument_list" | "compound_statement"
                )
            }) {
                node = n.parent();
            }
            if node.is_none_or(|n| n.kind() == "compound_statement") {
                decline!("a branch view falls outside initializer or argument syntax");
            }
        }
        // Guard validation needs every call site, not a branch-dependent
        // first call (53cc9278).
        let result = super::engine::extract_generic_with(path, &config, Some(&view), true);
        if crate::build::truthy(&result["parse_errors"]) || crate::build::truthy(&result["error"]) {
            decline!("a branch view still has parse errors");
        }
        let Value::Object(mut result) = result else {
            decline!("a branch view still has parse errors");
        };
        match &merged {
            None => {
                let mut first = result
                    .iter()
                    .filter(|(k, _)| !KEYS.contains(&k.as_str()))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect::<Map<_, _>>();
                for key in KEYS {
                    first.insert(key.into(), json!([]));
                }
                merged = Some(first);
            }
            Some(previous) => {
                let keys = result
                    .keys()
                    .chain(previous.keys())
                    .filter(|k| !KEYS.contains(&k.as_str()))
                    .cloned()
                    .collect::<BTreeSet<_>>();
                if keys.iter().any(|k| result.get(k) != previous.get(k)) {
                    decline!("branch views have incompatible resolver metadata");
                }
            }
        }
        let merged = merged.as_mut().unwrap();
        for key in KEYS {
            let Some(Value::Array(records)) = result.remove(key) else {
                continue;
            };
            for record in records {
                if key == "nodes" {
                    let id = record["id"].as_str().unwrap_or("").to_string();
                    let previous = node_ids.entry(id).or_insert_with(|| record.clone());
                    if *previous != record {
                        decline!("branch views have conflicting symbol identities");
                    }
                }
                let signature = canonical(&record);
                let views = seen.get_mut(key).unwrap();
                if !views.contains_key(&signature) {
                    merged[key].as_array_mut().unwrap().push(record);
                }
                *views.entry(signature).or_insert(0) |= 1 << view_index;
            }
        }
    }
    let Some(mut merged) = merged else {
        return original;
    };
    coverage["status"] = json!("recovered");
    // The durable file range map also covers later resolver-created edges.
    for key in KEYS {
        let Some(records) = merged.get_mut(key).and_then(Value::as_array_mut) else {
            continue;
        };
        for record in records {
            let line = record["source_location"]
                .as_str()
                .and_then(|l| LOCATION.captures(l))
                .and_then(|c| c[1].parse::<i64>().ok())
                .unwrap_or(0);
            let guards = groups
                .iter()
                .enumerate()
                .flat_map(|(i, g)| {
                    (0..g.branches.len())
                        .filter(move |&b| {
                            let (start, end) = g.branch_lines(b);
                            start <= line && line <= end
                        })
                        .map(move |b| (i, b))
                })
                .collect::<Vec<_>>();
            let expected = choices
                .iter()
                .enumerate()
                .filter(|(_, choice)| {
                    guards
                        .iter()
                        .filter(|(i, _)| selected.contains(i))
                        .all(|&(i, b)| choice[i] == b)
                })
                .fold(0u64, |acc, (v, _)| acc | (1 << v));
            if seen[key].get(&canonical(record)).copied() != Some(expected) {
                // A split callee or type may start before the guard choosing
                // its name.
                coverage["status"] = json!("unrecovered");
                decline!("branch-spanning records lack source guard provenance");
            }
            let conditions = guards
                .iter()
                .map(|&(i, b)| json!({"group_line": groups[i].line, "branch": b}))
                .collect::<Vec<_>>();
            if !conditions.is_empty() {
                if !record["metadata"].is_object() {
                    record["metadata"] = json!({});
                }
                record["metadata"]["cpp_conditions"] = json!(conditions);
            }
        }
    }
    annotate(Value::Object(merged), &coverage)
}

/// `_stamp_cpp_condition_provenance`: the recovered branch ranges of each
/// file, applied to the edges resolvers created later and to parked C++
/// call sites.
pub fn stamp_condition_provenance<E: Rec>(nodes: &mut [Value], edges: &mut [E]) {
    let posix = |s: &str| crate::fsutil::rel_string(Path::new(s));
    let mut ranges: BTreeMap<String, Vec<(i64, i64, i64, usize)>> = BTreeMap::new();
    for node in nodes.iter() {
        let coverage = &node["metadata"]["cpp_conditional_recovery"];
        if coverage["status"] != "recovered" {
            continue;
        }
        let (Some(sf), Some(groups)) = (
            node["source_file"].as_str().filter(|s| !s.is_empty()),
            coverage["groups"].as_array(),
        ) else {
            continue;
        };
        let sf = posix(sf);
        for group in groups {
            let (Some(line), Some(branches)) =
                (group["line"].as_i64(), group["branches"].as_array())
            else {
                continue;
            };
            for (index, branch) in branches.iter().enumerate() {
                let (Some(start), Some(end)) =
                    (branch["start_line"].as_i64(), branch["end_line"].as_i64())
                else {
                    continue;
                };
                ranges
                    .entry(sf.clone())
                    .or_default()
                    .push((start, end, line, index));
            }
        }
    }
    if ranges.is_empty() {
        return;
    }
    let conditions = |file: Option<&Value>, location: Option<&Value>| -> Option<Value> {
        let sf = posix(&match file {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        });
        let location = match location {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        let line = LOCATION
            .captures(&location)
            .and_then(|c| c[1].parse::<i64>().ok())?;
        let found = ranges
            .get(&sf)?
            .iter()
            .filter(|(start, end, _, _)| *start <= line && line <= *end)
            .map(|(_, _, group_line, branch)| json!({"group_line": group_line, "branch": branch}))
            .collect::<Vec<_>>();
        (!found.is_empty()).then(|| json!(found))
    };
    for edge in edges.iter_mut() {
        let Some(found) = conditions(edge.rec_get("source_file"), edge.rec_get("source_location"))
        else {
            continue;
        };
        let metadata = match edge.rec_get("metadata") {
            None => Some(json!({"cpp_conditions": found})),
            Some(Value::Object(m)) => {
                let mut m = m.clone();
                m.insert("cpp_conditions".into(), found);
                Some(Value::Object(m))
            }
            Some(_) => None,
        };
        if let Some(metadata) = metadata {
            edge.rec_set("metadata", metadata);
        }
    }
    for node in nodes.iter_mut() {
        let Some(entries) = node
            .get_mut("metadata")
            .and_then(|m| m.get_mut(crate::cross_repo_calls::UNRESOLVED_CALLS_KEY))
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        for entry in entries.iter_mut().filter(|e| e["lang"] == "cpp") {
            let Some(found) = conditions(entry.get("file"), entry.get("line")) else {
                continue;
            };
            if entry.get("metadata").is_none() {
                entry["metadata"] = json!({});
            }
            if let Some(m) = entry["metadata"].as_object_mut() {
                m.insert("cpp_conditions".into(), found);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_read_nested_ranges_without_evaluating() {
        let source = b"#if A\nint a;\n#ifdef B\nint b;\n#endif\n#else\nint c;\n#endif\n";
        let (groups, problem) = groups(source);
        assert!(problem.is_none());
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[1].parent, Some((0, 0)));
        assert_eq!(groups[0].branches.len(), 2);
        // The nested group gets an implicit else.
        assert_eq!(groups[1].branches.len(), 2);
        assert_eq!(groups[1].branches[1]["implicit"], true);
    }

    #[test]
    fn malformed_and_unbalanced_directives_are_reported() {
        assert_eq!(
            groups(b"#if\n#endif\n").1,
            Some("malformed conditional directive")
        );
        assert_eq!(
            groups(b"#endif\n").1,
            Some("unbalanced conditional directives")
        );
        assert_eq!(
            groups(b"#if A\n#else\n#elif B\n#endif\n").1,
            Some("conditional branch after else")
        );
    }

    #[test]
    fn expression_groups_need_an_open_expression_bracket() {
        let source = b"int v[] = {\n#if A\n1,\n#else\n2,\n#endif\n};\n#if B\nint x;\n#endif\n";
        let (g, _) = groups(source);
        assert_eq!(expression_groups(source, &g), BTreeSet::from([0]));
    }

    /// Upstream `test_initializer_recovery_preserves_bytes_and_locations`
    /// watched every parsed view through a monkeypatch; the views are
    /// checked here directly.
    #[test]
    fn branch_views_keep_length_line_breaks_and_only_blank() {
        let source = "// \u{e9} byte offsets\r\nnamespace Demo {\r\nint values[] = {\r\n1,\r\n\
                      #ifndef NDEBUG\r\n2,\r\n#endif\r\n3\r\n};\r\nvoid After() {}\r\n}\r\n"
            .as_bytes();
        let (g, problem) = groups(source);
        assert!(problem.is_none());
        let selected = expression_groups(source, &g);
        assert_eq!(selected, BTreeSet::from([0]));
        let breaks = |b: &[u8]| {
            b.iter()
                .enumerate()
                .filter(|(_, c)| matches!(**c, b'\r' | b'\n'))
                .map(|(i, _)| i)
                .collect::<Vec<_>>()
        };
        for choice in [vec![0], vec![1]] {
            let view = branch_view(source, &g, &selected, &choice);
            assert_eq!(view.len(), source.len());
            assert_eq!(breaks(&view), breaks(source));
            assert!(source.iter().zip(&view).all(|(a, b)| a == b || *b == b' '));
            assert!(!has_error(&view));
        }
    }

    #[test]
    fn spliced_line_comments_hide_directive_looking_lines() {
        let source = b"int values[] = {\n// continued comment \\\n#if PHANTOM\n1,\n\
                       // another continued comment \\\n#endif\n#ifndef REAL\n2,\n#endif\n0};\n";
        let (g, problem) = groups(source);
        assert!(problem.is_none());
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].branches[0]["directive"], "#ifndef REAL");
    }

    #[test]
    fn spliced_non_directive_line_is_no_group() {
        let (g, problem) = groups(b"int values[] = { \\\n#if PHANTOM\n1};\n");
        assert!(g.is_empty());
        assert!(problem.is_none());
    }
}
