// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extract.py
//! File wrappers, source normalization and rationale extraction from extract.py.
use crate::{
    Result,
    extractors::{
        base::{file_stem, make_id, read_source_bytes, read_source_text, read_text},
        engine, engine_config,
        engine_types::{KindName, children},
        resolution_facts::walk,
        resolution_js as js,
    },
    io_compat,
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path, sync::LazyLock};
use tree_sitter::Node;
pub fn suffix(path: &Path) -> String {
    path.extension()
        .map(|s| format!(".{}", s.to_string_lossy().to_lowercase()))
        .unwrap_or_default()
}
pub fn generic(path: &Path, language: &str, source: Option<&[u8]>) -> Value {
    generic_with(path, language, source, false)
}
/// [`generic`], keeping every call site's edge when `preserve_call_sites`.
pub fn generic_with(
    path: &Path,
    language: &str,
    source: Option<&[u8]>,
    preserve_call_sites: bool,
) -> Value {
    match engine_config::config(language) {
        Ok(c) => engine::extract_generic_with(path, &c, source, preserve_call_sites),
        Err(_) => json!({"nodes":[],"edges":[],"error":format!("Unknown parser: {language}")}),
    }
}
fn arr<'a>(r: &'a mut Value, key: &str) -> &'a mut Vec<Value> {
    if !r[key].is_array() {
        r[key] = json!([]);
    }
    r[key].as_array_mut().unwrap()
}
fn node(id: &str, label: &str, path: &Path, line: usize, kind: &str) -> Value {
    json!({"id":id,"label":label,"file_type":kind,"source_file":path,"source_location":format!("L{line}")})
}
fn edge(src: &str, tgt: &str, rel: &str, path: &Path, line: usize) -> Value {
    json!({"source":src,"target":tgt,"relation":rel,"confidence":"EXTRACTED","source_file":path,"source_location":format!("L{line}"),"weight":1.0})
}
/// Port of `graphify.extract._shorten_rationale_label`, i.e. Python's
/// `textwrap.shorten(text, width, placeholder="…")` (a `TextWrapper` with
/// `max_lines=1`, `break_long_words=True`, `break_on_hyphens=True`) plus the
/// upstream fallback to plain character truncation when the result would be
/// content-free. Lengths are in code points, like Python `len`.
/// Credential-shaped text is redacted first (Graphify 0.9.93, #4566): a token
/// cut by the truncation could not be recognized afterwards.
pub fn shorten_rationale(text: &str, width: usize) -> String {
    let text = crate::security::redact_secrets(text);
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let label = textwrap_shorten(&flat, width, '…');
    if label.is_empty() || label == "…" {
        if flat.chars().count() <= width {
            return flat;
        }
        let mut out: String = flat.chars().take(width.saturating_sub(1)).collect();
        out.push('…');
        return out;
    }
    label
}
fn tw_is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}
fn tw_is_letter(c: char) -> bool {
    tw_is_word(c) && !c.is_numeric()
}
fn tw_is_word_punct(c: char) -> bool {
    tw_is_word(c) || matches!(c, '!' | '"' | '\'' | '&' | '.' | ',' | '?')
}
/// `TextWrapper._split` with `break_on_hyphens=True` (`wordsep_re`) applied
/// to already-flattened text (single spaces, no tabs). Returns chunks as
/// `Vec<char>` so lengths follow Python code-point semantics.
fn tw_split(chars: &[char]) -> Vec<Vec<char>> {
    let n = chars.len();
    let mut out = Vec::new();
    let mut s = 0;
    while s < n {
        if chars[s] == ' ' {
            let mut e = s;
            while e < n && chars[e] == ' ' {
                e += 1;
            }
            out.push(chars[s..e].to_vec());
            s = e;
            continue;
        }
        // em-dash between words: (?<=wp) -{2,} (?=\w)
        if chars[s] == '-' && s > 0 && tw_is_word_punct(chars[s - 1]) {
            let mut e = s;
            while e < n && chars[e] == '-' {
                e += 1;
            }
            if e - s >= 2 && e < n && tw_is_word(chars[e]) {
                out.push(chars[s..e].to_vec());
                s = e;
                continue;
            }
        }
        // word, possibly hyphenated: nws+? followed by one of three endings
        let mut e = s + 1;
        loop {
            let at_end = e == n || chars[e] == ' ';
            if at_end {
                break;
            }
            let hyphen_split = chars[e - 1] == '-'
                && ((e >= 3 && tw_is_letter(chars[e - 3]) && tw_is_letter(chars[e - 2]))
                    || (e >= 4
                        && tw_is_letter(chars[e - 4])
                        && chars[e - 3] == '-'
                        && tw_is_letter(chars[e - 2])))
                && tw_is_letter(chars[e])
                && ((e + 1 < n && tw_is_letter(chars[e + 1]))
                    || (e + 2 < n && chars[e + 1] == '-' && tw_is_letter(chars[e + 2])));
            if hyphen_split {
                break;
            }
            let em_dash = tw_is_word_punct(chars[e - 1]) && chars[e] == '-' && {
                let mut k = e;
                while k < n && chars[k] == '-' {
                    k += 1;
                }
                k - e >= 2 && k < n && tw_is_word(chars[k])
            };
            if em_dash {
                break;
            }
            e += 1;
        }
        out.push(chars[s..e].to_vec());
        s = e;
    }
    out
}
fn tw_blank(c: &[char]) -> bool {
    c.iter().all(|x| *x == ' ')
}
/// `TextWrapper(width, max_lines=1, placeholder).fill(text)` for flattened text.
fn textwrap_shorten(flat: &str, width: usize, placeholder: char) -> String {
    let chars: Vec<char> = flat.chars().collect();
    let mut chunks = tw_split(&chars);
    chunks.reverse();
    let mut cur: Vec<Vec<char>> = Vec::new();
    let mut cur_len = 0usize;
    while let Some(l) = chunks.last().map(Vec::len) {
        if cur_len + l <= width {
            cur.push(chunks.pop().unwrap());
            cur_len += l;
        } else {
            break;
        }
    }
    if chunks.last().is_some_and(|c| c.len() > width) {
        // _handle_long_word with break_long_words=True, break_on_hyphens=True
        let space_left = if width < 1 { 1 } else { width - cur_len };
        let chunk = chunks.pop().unwrap();
        let mut end = space_left.min(chunk.len());
        if chunk.len() > space_left
            && let Some(h) = chunk[..space_left].iter().rposition(|c| *c == '-')
            && h > 0
            && chunk[..h].iter().any(|c| *c != '-')
        {
            end = h + 1;
        }
        cur.push(chunk[..end].to_vec());
        chunks.push(chunk[end..].to_vec());
        cur_len = cur.iter().map(Vec::len).sum();
    }
    if cur.last().is_some_and(|c| tw_blank(c)) {
        cur_len -= cur.last().unwrap().len();
        cur.pop();
    }
    if cur.is_empty() {
        return String::new();
    }
    let only_trailing_blank = chunks.len() == 1 && tw_blank(&chunks[0]);
    if (chunks.is_empty() || only_trailing_blank) && cur_len <= width {
        return cur.concat().into_iter().collect();
    }
    while let Some(last) = cur.last() {
        if !tw_blank(last) && cur_len < width {
            let mut s: String = cur.concat().into_iter().collect();
            s.push(placeholder);
            return s;
        }
        cur_len -= last.len();
        cur.pop();
    }
    placeholder.to_string()
}
pub fn autogenerated_python(source: &[u8]) -> bool {
    static REVISION: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?m)^revision\s*[:=]").unwrap());
    let head = String::from_utf8_lossy(&source[..source.len().min(2048)]);
    [
        "DO NOT EDIT",
        "@generated",
        "Generated by the protocol buffer",
    ]
    .iter()
    .any(|s| head.contains(s))
        || (head.contains("def upgrade(")
            && head.contains("down_revision")
            && REVISION.is_match(&head))
        || (head.contains("class Migration(migrations.Migration)") && head.contains("operations"))
}
fn add_rationale(path: &Path, r: &mut Value, text: &str, line: usize, parent: &str) {
    let id = make_id([
        file_stem(path).as_str(),
        "rationale",
        line.to_string().as_str(),
    ]);
    if !arr(r, "nodes").iter().any(|n| n["id"] == id) {
        arr(r, "nodes").push(node(
            &id,
            &shorten_rationale(text, 80),
            path,
            line,
            "rationale",
        ));
    }
    arr(r, "edges").push(edge(&id, parent, "rationale_for", path, line));
}
fn docstring(n: Node<'_>, s: &[u8]) -> Option<(String, usize)> {
    for c in children(n) {
        if c.kind_name() == "comment" {
            continue;
        }
        if c.kind_name() == "expression_statement" {
            for sub in children(c) {
                if matches!(sub.kind_name(), "string" | "concatenated_string") {
                    let t = read_text(sub, s)
                        .trim_matches(['\'', '"'])
                        .trim()
                        .to_string();
                    if t.chars().count() > 20 {
                        return Some((t, c.start_position().row + 1));
                    }
                }
            }
        }
        break;
    }
    None
}
pub fn python_rationale(path: &Path, r: &mut Value) {
    let Some(parsed) =
        crate::extractors::parse_cache::parse(path, "python", tree_sitter_python::LANGUAGE.into())
    else {
        return;
    };
    let source: &[u8] = &parsed.source;
    let root = parsed.tree.root_node();
    let file = make_id([path.to_string_lossy().as_ref()]);
    // `sys.path.insert(...)` / `sys.path.append(...)` with a string: a
    // directory plain imports resolve in (Graphify 0.9.114, #5253).
    let mut sys_path = vec![];
    for stmt in children(root) {
        if stmt.kind_name() != "expression_statement" {
            continue;
        }
        for call in children(stmt) {
            if call.kind_name() != "call" {
                continue;
            }
            let Some(function) = call
                .child_by_field_name("function")
                .filter(|f| f.kind_name() == "attribute")
            else {
                continue;
            };
            let (Some(attr), Some(object)) = (
                function.child_by_field_name("attribute"),
                function
                    .child_by_field_name("object")
                    .filter(|o| o.kind_name() == "attribute"),
            ) else {
                continue;
            };
            let (Some(sub_attr), Some(sub_object)) = (
                object.child_by_field_name("attribute"),
                object.child_by_field_name("object"),
            ) else {
                continue;
            };
            if &source[sub_object.byte_range()] != b"sys"
                || &source[sub_attr.byte_range()] != b"path"
                || !matches!(&source[attr.byte_range()], b"insert" | b"append")
            {
                continue;
            }
            for a in call
                .child_by_field_name("arguments")
                .map(children)
                .unwrap_or_default()
            {
                if matches!(a.kind_name(), "string" | "concatenated_string") {
                    let value = String::from_utf8_lossy(&source[a.byte_range()])
                        .trim_matches(['"', '\''])
                        .to_string();
                    if !value.is_empty() {
                        sys_path.push(value);
                    }
                }
            }
        }
    }
    if !sys_path.is_empty() {
        r["_python_sys_path_entries"] = serde_json::json!(sys_path);
    }
    if !autogenerated_python(source)
        && let Some((text, line)) = docstring(root, source)
    {
        add_rationale(path, r, &text, line, &file);
    }
    // Every node waits on the stack with its owner's id; the ids are shared
    // rather than copied per node.
    let file_id: std::rc::Rc<str> = file.as_str().into();
    let mut stack = vec![(root, file_id)];
    while let Some((n, parent)) = stack.pop() {
        let kind = n.kind_name();
        if matches!(kind, "class_definition" | "function_definition") {
            if let (Some(name), Some(body)) =
                (n.child_by_field_name("name"), n.child_by_field_name("body"))
            {
                let name = read_text(name, source);
                // A nested class's id hangs off its enclosing class, as a
                // method's does (#4228).
                let id = if *parent == *file {
                    make_id([file_stem(path).as_str(), name.as_str()])
                } else {
                    make_id([&*parent, name.as_str()])
                };
                if let Some((text, line)) = docstring(body, source) {
                    add_rationale(path, r, &text, line, &id);
                }
                if kind == "class_definition" {
                    let id: std::rc::Rc<str> = id.into();
                    stack.extend(children(body).into_iter().rev().map(|n| (n, id.clone())));
                }
            }
            continue;
        }
        stack.extend(children(n).into_iter().rev().map(|n| (n, parent.clone())));
    }
    // `# {tag}:` for each rationale tag, spelled out once instead of per line.
    const TAGS: [&str; 7] = [
        "# NOTE:",
        "# IMPORTANT:",
        "# HACK:",
        "# WHY:",
        "# RATIONALE:",
        "# TODO:",
        "# FIXME:",
    ];
    for (i, line) in String::from_utf8_lossy(source).lines().enumerate() {
        let t = line.trim();
        if TAGS.iter().any(|p| t.starts_with(p)) {
            add_rationale(path, r, t, i + 1, &file);
        }
    }
}
pub fn js_rationale(path: &Path, r: &mut Value) {
    static REFERENCES: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)\b(ADR[- ]?\d{1,5}|RFC[- ]?\d{1,5})\b").unwrap());
    let Ok(source) = read_source_text(path, false) else {
        return;
    };
    let file = make_id([path.to_string_lossy().as_ref()]);
    let mut seen = BTreeSet::new();
    // `// {tag}:` and `* {tag}:` for each rationale tag, spelled out once.
    const TAGS: [&str; 14] = [
        "// NOTE:",
        "* NOTE:",
        "// IMPORTANT:",
        "* IMPORTANT:",
        "// HACK:",
        "* HACK:",
        "// WHY:",
        "* WHY:",
        "// RATIONALE:",
        "* RATIONALE:",
        "// TODO:",
        "* TODO:",
        "// FIXME:",
        "* FIXME:",
    ];
    for (i, line) in source.lines().enumerate() {
        let t = line.trim();
        if TAGS.iter().any(|p| t.starts_with(p)) {
            add_rationale(path, r, t.trim_start_matches(['/', '*', ' ']), i + 1, &file);
        }
        if t.starts_with("//") || t.starts_with("/*") || t.starts_with('*') {
            for cap in REFERENCES.captures_iter(t) {
                let tok = cap[1].to_uppercase();
                let kind = &tok[..3];
                let num = tok[3..].trim_start_matches(['-', ' ']);
                let label = if kind == "ADR" {
                    format!("ADR-{num:0>4}")
                } else {
                    format!("RFC-{num}")
                };
                if !seen.insert(label.clone()) {
                    continue;
                }
                let id = make_id(["docref", label.as_str()]);
                if !arr(r, "nodes").iter().any(|n| n["id"] == id) {
                    arr(r, "nodes").push(node(&id, &label, path, i + 1, "doc_ref"));
                }
                arr(r, "edges").push(edge(&file, &id, "cites", path, i + 1));
            }
        }
    }
}
static TS_TYPED_TAG: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    regex::bytes::Regex::new(r"(?-u)([A-Za-z_$][A-Za-z0-9_$]*)(<\s*\{[^{}]*\}\s*\[\s*\]\s*>)")
        .unwrap()
});
static TS_QUALIFIED_IMPORT_TYPE: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    regex::bytes::Regex::new(
        r#"(?-u)\bimport\s*\(\s*['"][^'"\r\n]+['"]\s*\)\s*\.([A-Za-z_$][A-Za-z0-9_$]*)"#,
    )
    .unwrap()
});
fn ts_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}
/// Whether `source[at..]` is ASCII whitespace then `next`.
fn followed_by(source: &[u8], at: usize, next: u8) -> bool {
    source[at..]
        .iter()
        .find(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c))
        .is_some_and(|b| *b == next)
}
/// `_TS_QUALIFIED_IMPORT_TYPE_RE` matches: `(start, name start)` of each
/// `import("m").Name` followed by `<`.
fn ts_qualified_import_types(source: &[u8]) -> Vec<(usize, usize)> {
    TS_QUALIFIED_IMPORT_TYPE
        .captures_iter(source)
        .filter_map(|c| {
            let (whole, name) = (c.get(0)?, c.get(1)?);
            followed_by(source, name.end(), b'<').then_some((whole.start(), name.start()))
        })
        .collect()
}
/// `_normalize_ts_tag_and_import_annotations` (Graphify 0.9.102; typed
/// tags the grammar confirms since 0.9.123, 732a3aed): a typed
/// tagged template with an object-array type (`` tag<{a: T}[]>`...` ``) and an
/// import-qualified generic annotation (`import("m").Name<T>`) are valid
/// TypeScript the grammar can lose later declarations over. Only confirmed
/// type syntax is blanked, in place, so lines and byte offsets stay.
pub fn normalize_ts_tag_and_import_annotations(source: &[u8], tsx: bool) -> Option<Vec<u8>> {
    let tags = TS_TYPED_TAG
        .captures_iter(source)
        .filter_map(|c| {
            let (tag, types) = (c.get(1)?, c.get(2)?);
            (tag.start() == 0 || !ts_ident_byte(source[tag.start() - 1]))
                .then_some(())
                .filter(|_| followed_by(source, types.end(), b'`'))
                .map(|_| (tag.start(), types.start(), types.end()))
        })
        .collect::<Vec<_>>();
    let imports = ts_qualified_import_types(source);
    let endings = crate::extractors::typescript_tags::typed_tag_endings(source);
    if endings.is_empty() && tags.is_empty() && imports.is_empty() {
        return None;
    }
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(
            &if tsx {
                tree_sitter_typescript::LANGUAGE_TSX
            } else {
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT
            }
            .into(),
        )
        .ok()?;
    let original = crate::extractors::base::parse_or_decline(&mut parser, source)?;
    let root = original.root_node();
    // Typed tagged templates the grammar confirms (Graphify 0.9.123,
    // 732a3aed, #5590), on every file with such an ending.
    let tagged = crate::extractors::typescript_tags::mask_ts_tag_type_arguments(
        source,
        &mut parser,
        root,
        &endings,
    );
    // A missing token at the template's backtick tells the grammar failure
    // from a correctly parsed expression.
    let missing = if root.has_error() && !tags.is_empty() {
        walk(root)
            .into_iter()
            .filter(|n| n.is_missing())
            .map(|n| n.start_byte())
            .collect::<Vec<_>>()
    } else {
        vec![]
    };
    let code = |at: usize| {
        root.descendant_for_byte_range(at, at + 1)
            .is_none_or(is_code)
    };
    // (start, end, anchor, is a tag)
    let mut candidates = vec![];
    for (tag, start, end) in tags {
        if let Some(backtick) = source[end..]
            .iter()
            .position(|b| *b == b'`')
            .map(|i| end + i)
            && missing.iter().any(|&pos| end <= pos && pos <= backtick)
            && code(tag)
        {
            candidates.push((start, end, tag, true));
        }
    }
    if root.has_error() {
        for (start, name) in imports {
            if code(start) {
                candidates.push((start, name, name, false));
            }
        }
    }
    if candidates.is_empty() {
        return tagged;
    }
    let base = tagged.as_deref().unwrap_or(source);
    let mut masked = base.to_vec();
    for &(start, end, _, _) in &candidates {
        for b in &mut masked[start..end] {
            if !matches!(*b, b'\r' | b'\n') {
                *b = b' ';
            }
        }
    }
    let Some(recovered) = crate::extractors::base::parse_or_decline(&mut parser, &masked) else {
        return tagged;
    };
    let mut result = base.to_vec();
    let mut accepted = false;
    for (start, end, anchor, tag) in candidates {
        let mut node = recovered
            .root_node()
            .descendant_for_byte_range(anchor, anchor + 1);
        while let Some(n) = node {
            if !tag && n.kind() == "type_annotation" {
                result[start..end].copy_from_slice(&masked[start..end]);
                accepted = true;
                break;
            }
            if tag && n.kind() == "call_expression" {
                if n.child_by_field_name("arguments")
                    .is_some_and(|a| a.kind() == "template_string")
                {
                    result[start..end].copy_from_slice(&masked[start..end]);
                    accepted = true;
                }
                break;
            }
            node = n.parent();
        }
    }
    if accepted { Some(result) } else { tagged }
}
fn is_code(mut n: Node<'_>) -> bool {
    let mut substitution = false;
    loop {
        if matches!(n.kind(), "comment" | "string" | "regex" | "regex_pattern") {
            return false;
        }
        if n.kind() == "template_substitution" {
            substitution = true;
        } else if n.kind() == "template_string" && !substitution {
            return false;
        }
        if let Some(p) = n.parent() {
            n = p
        } else {
            break;
        }
    }
    true
}
/// `_normalize_ts_export_type_star`: blank the `type` of TS 5.0's
/// `export type * from "..."`, which tree-sitter-typescript 0.23 rejects (the
/// whole file was dropped), so it parses as the plain `export * from "..."`
/// re-export; every other byte and offset is kept (#3942). `None` when the
/// file has no such statement.
pub fn normalize_ts_export_type_star(source: &[u8]) -> Option<Vec<u8>> {
    static RE: LazyLock<regex::bytes::Regex> =
        LazyLock::new(|| regex::bytes::Regex::new(r"(?-u)\bexport\s+(type)\s*\*").unwrap());
    let mut masked: Option<Vec<u8>> = None;
    for c in RE.captures_iter(source) {
        let word = c.get(1).unwrap().range();
        masked.get_or_insert_with(|| source.to_vec())[word].fill(b' ');
    }
    masked
}
/// `_TS_IMPORT_CALL_RE`: `import("m")` with a literal specifier.
static TS_IMPORT_CALL: LazyLock<Option<regex::bytes::Regex>> = LazyLock::new(|| {
    regex::bytes::Regex::new(r#"\bimport\s*\(\s*['\"][^'\"\r\n]+['\"]\s*\)"#).ok()
});
/// Start offsets of the `import("m")` calls in `source` that `normalized` (an
/// in-place repair of it) blanked: import types, not executable imports
/// (Graphify 0.9.103, #4992).
fn blanked_import_calls(source: &[u8], normalized: &[u8]) -> Vec<usize> {
    let Some(re) = TS_IMPORT_CALL.as_ref() else {
        return vec![];
    };
    re.find_iter(source)
        .map(|m| m.start())
        .filter(|&start| normalized.get(start..start + 6) != Some(b"import".as_slice()))
        .collect()
}
/// Start offsets of the `import("m")` calls of a TypeScript file that sit
/// in a type context of its parse (`js_import_is_type_only`, Graphify
/// 0.9.103, #4992).
fn ts_type_only_import_calls(source: &[u8], tsx: bool) -> Vec<usize> {
    let Some(re) = TS_IMPORT_CALL.as_ref() else {
        return vec![];
    };
    let starts: Vec<usize> = re.find_iter(source).map(|m| m.start()).collect();
    if starts.is_empty() {
        return starts;
    }
    let mut parser = tree_sitter::Parser::new();
    let language = if tsx {
        tree_sitter_typescript::LANGUAGE_TSX
    } else {
        tree_sitter_typescript::LANGUAGE_TYPESCRIPT
    };
    if parser.set_language(&language.into()).is_err() {
        return vec![];
    }
    let Some(tree) = crate::extractors::base::parse_or_decline(&mut parser, source) else {
        return vec![];
    };
    let root = tree.root_node();
    starts
        .into_iter()
        .filter(|&start| {
            root.descendant_for_byte_range(start, start + 1)
                .is_some_and(crate::extractors::engine_scope::js_import_is_type_only)
        })
        .collect()
}
pub fn normalize_ts_import_types(source: &[u8], tsx: bool) -> Option<Vec<u8>> {
    let re = TS_IMPORT_CALL.as_ref()?;
    let matches = re.find_iter(source).collect::<Vec<_>>();
    if matches.is_empty() {
        return None;
    }
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(
            &if tsx {
                tree_sitter_typescript::LANGUAGE_TSX
            } else {
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT
            }
            .into(),
        )
        .ok()?;
    let original = crate::extractors::base::parse_or_decline(&mut parser, source)?;
    let orig = original.root_node();
    let ranges = walk(orig)
        .into_iter()
        .filter(|n| n.kind() == "type_arguments")
        .map(|n| (n.start_byte(), n.end_byte()))
        .collect::<Vec<_>>();
    let matches = matches
        .into_iter()
        .filter(|m| {
            orig.descendant_for_byte_range(m.start(), m.start() + 1)
                .is_none_or(is_code)
                && !ranges
                    .iter()
                    .any(|(a, b)| *a <= m.start() && m.start() < *b)
        })
        .collect::<Vec<_>>();
    if matches.is_empty() {
        return None;
    }
    let mut masked = source.to_vec();
    let blank = |bytes: &mut [u8]| {
        for b in bytes.iter_mut() {
            if !matches!(*b, b'\n' | b'\r') {
                *b = b' ';
            }
        }
        if let Some(b) = bytes.first_mut() {
            *b = b'T';
        }
    };
    for m in &matches {
        blank(&mut masked[m.range()]);
    }
    let tree = crate::extractors::base::parse_or_decline(&mut parser, &masked)?;
    let ranges = walk(tree.root_node())
        .into_iter()
        .filter(|n| {
            n.kind() == "type_arguments"
                && n.parent()
                    .is_some_and(|p| matches!(p.kind(), "call_expression" | "new_expression"))
        })
        .map(|n| (n.start_byte(), n.end_byte()))
        .collect::<Vec<_>>();
    let errors = walk(orig)
        .into_iter()
        .filter(|n| n.kind() == "ERROR" || n.is_error())
        .collect::<Vec<_>>();
    let mut out = source.to_vec();
    let mut changed = false;
    for m in matches {
        if ranges.iter().any(|(a, b)| {
            *a <= m.start()
                && m.start() < *b
                && (orig.descendant_for_byte_range(*a, *a + 1).is_none_or(|n| {
                    n.kind() != "<" || n.parent().is_none_or(|p| p.kind() != "binary_expression")
                }) || errors
                    .iter()
                    .any(|e| e.start_byte() <= b + 2 && e.end_byte() >= b.saturating_sub(1)))
        }) {
            blank(&mut out[m.range()]);
            changed = true;
        }
    }
    changed.then_some(out)
}
fn blank_text(s: &str) -> String {
    s.chars()
        .map(|c| if matches!(c, '\n' | '\r') { c } else { ' ' })
        .collect()
}
pub fn normalize_cpp_cli(source: &[u8]) -> Option<Vec<u8>> {
    static CLI: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\b(?:ref|value)\s+(?:class|struct)\b|\binterface\s+class\b|\bgcnew\b|\[\s*(?:assembly|module)\s*:").unwrap()
    });
    static REF_VALUE_PREFIX: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(\b(?:(?:public|private|protected)\s+)?\b(?:ref|value)\s+)(class|struct)\b",
        )
        .unwrap()
    });
    static INTERFACE_PREFIX: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(\b(?:(?:public|private|protected)\s+)?\binterface\s+)(class)\b")
            .unwrap()
    });
    static GCNEW: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\bgcnew\b").unwrap());
    static HANDLE_DELIM: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"([A-Za-z0-9_>])[\^%]\s*[,)\]>;]").unwrap());
    static HANDLE_IDENT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(\b[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)+|\b[A-Z][A-Za-z0-9_]*[a-z][A-Za-z0-9_]*|\b[A-Z]|\b(?:bool|char|wchar_t|short|int|long|float|double|unsigned|signed)|>)[\^%](\s+[A-Za-z_])").unwrap()
    });
    static ATTR: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\[\s*(?:assembly|module)\s*:[^\[\]]*\]").unwrap());
    let text = String::from_utf8_lossy(source);
    if !CLI.is_match(&text) {
        return None;
    }
    let mut out = REF_VALUE_PREFIX
        .replace_all(&text, |c: &regex::Captures| {
            format!("{}{}", blank_text(&c[1]), &c[2])
        })
        .into_owned();
    out = INTERFACE_PREFIX
        .replace_all(&out, |c: &regex::Captures| {
            format!("{}{}", blank_text(&c[1]), &c[2])
        })
        .into_owned();
    out = GCNEW.replace_all(&out, "new  ").into_owned();
    // The next match may begin with the character this one ended with
    // (`List<String^>^>`), so each search starts right after the handle.
    for handle in [&HANDLE_DELIM, &HANDLE_IDENT] {
        let mut pos = 0;
        while let Some(c) = handle.captures_at(&out, pos) {
            let prefix_end = c.get(1).unwrap().end();
            // SAFETY: `prefix_end` is immediately followed by ASCII `^` or `%`.
            unsafe {
                out.as_bytes_mut()[prefix_end] = b' ';
            }
            pos = prefix_end + 1;
        }
    }
    out = ATTR
        .replace_all(&out, |c: &regex::Captures| blank_text(&c[0]))
        .into_owned();
    Some(out.into_bytes())
}
/// `_normalize_cpp_export_macros`: blank ALL-CAPS export macros between
/// `class`/`struct` and the type name (`class MODULE_API Widget : Base`),
/// stacked ones included, keeping every newline and byte offset (#3661). The
/// head of a range-based `for(class MACRO v : items)` and brace initialisers
/// (`struct MACRO v{1}`) are left alone; paren-attribute macros and template
/// specialisations are not handled, as upstream documents. The pattern is
/// upstream's bytes regex: its classes are ASCII and `\b` is the ASCII word
/// boundary spelled as a lookbehind.
///
/// Graphify 0.9.122 (a394308a, #5550) also blanks a conventional export
/// macro (`[A-Z][A-Z0-9_]*` ending in `EXPORT` or `_API`, non-empty prefix)
/// leading a function or variable declaration, except on a preprocessor
/// line or right after `class`/`struct`/`union`/`enum`. Since 0.9.123
/// (d48507c9, #5581) neither rule touches a match that starts inside a
/// comment or a string, char or raw-string literal.
pub fn normalize_cpp_export_macros(source: &[u8]) -> Vec<u8> {
    static RE: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
        regex::bytes::Regex::new(concat!(
            r"(?-u)\b((?:class|struct)[ \t\r\n]+)",
            r"((?:[A-Z][A-Z0-9_]*[ \t\r\n]+)+)",
            r"([A-Za-z_][A-Za-z0-9_]*(?:[ \t\r\n]+final)?[ \t\r\n]*)([:{])",
        ))
        .unwrap()
    });
    let decl = export_decl_macros(source);
    // The macros of a match. When what follows them is only `final`, the last
    // of the capital words is the type's name (`class MODULE_API UUID final`).
    let macros = |c: &regex::bytes::Captures| -> usize {
        let words = &c[2];
        if c[3].trim_ascii() != b"final" {
            return words.len();
        }
        words
            .trim_ascii_end()
            .iter()
            .rposition(u8::is_ascii_whitespace)
            .map_or(0, |i| i + 1)
    };
    let class_matches: Vec<_> = RE.captures_iter(source).filter(|c| macros(c) > 0).collect();
    if class_matches.is_empty() && decl.is_empty() {
        return source.to_vec();
    }
    let excluded = crate::extractors::cpp_conditional::comment_and_literal_spans(source);
    let is_excluded = |start: usize| {
        let i = excluded.partition_point(|(s, _)| *s <= start);
        i > 0 && start < excluded[i - 1].1
    };
    let space = |b: &u8| matches!(*b, b' ' | b'\t' | b'\r' | b'\n');
    let mut out = Vec::with_capacity(source.len());
    let mut last = 0;
    for c in class_matches {
        let whole = c.get(0).unwrap();
        out.extend_from_slice(&source[last..whole.start()]);
        last = whole.end();
        // `for(class MACRO var: items)`: preceded by `(`, not a declaration.
        let opens_paren = source[..whole.start()]
            .iter()
            .rev()
            .find(|b| !space(b))
            .is_some_and(|b| *b == b'(');
        // `struct MACRO var{1}`: a brace initialiser, not a class body.
        let initialiser = c.get(4).is_some_and(|m| m.as_bytes() == b"{")
            && source[whole.end()..]
                .iter()
                .find(|b| !space(b))
                .is_some_and(|b| b"0123456789\"'-".contains(b));
        if is_excluded(whole.start()) || opens_paren || initialiser {
            out.extend_from_slice(whole.as_bytes());
            continue;
        }
        out.extend_from_slice(&c[1]);
        let (macros, name) = c[2].split_at(macros(&c));
        out.extend(
            macros
                .iter()
                .map(|&b| if matches!(b, b'\r' | b'\n') { b } else { b' ' }),
        );
        out.extend_from_slice(name);
        out.extend_from_slice(&c[3]);
        out.extend_from_slice(&c[4]);
    }
    out.extend_from_slice(&source[last..]);
    // The declaration rule reads the class-rule output (same length).
    for (start, end) in export_decl_macros(&out) {
        if is_excluded(start) {
            continue;
        }
        let line_start = out[..start]
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |i| i + 1);
        let head = &out[line_start..start];
        let indent = head
            .iter()
            .take_while(|b| matches!(b, b' ' | b'\t'))
            .count();
        if head[indent..].starts_with(b"#") || after_elaborated_keyword(&out, start) {
            continue;
        }
        out[start..end].fill(b' ');
    }
    out
}

/// `_CPP_EXPORT_DECL_MACRO_RE` matches: a whole ASCII word of `[A-Z0-9_]`
/// starting with a capital, ending in `EXPORT` or `_API` after a non-empty
/// prefix, followed by whitespace and `[A-Za-z_:]`.
fn export_decl_macros(source: &[u8]) -> Vec<(usize, usize)> {
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut out = vec![];
    let mut i = 0;
    while i < source.len() {
        if !word(source[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < source.len() && word(source[i]) {
            i += 1;
        }
        let w = &source[start..i];
        let shaped = w[0].is_ascii_uppercase()
            && w.iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
            && ((w.len() > 6 && w.ends_with(b"EXPORT")) || (w.len() > 4 && w.ends_with(b"_API")));
        if !shaped {
            continue;
        }
        let gap = source[i..]
            .iter()
            .take_while(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
            .count();
        if gap > 0
            && source
                .get(i + gap)
                .is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b':'))
        {
            out.push((start, i));
        }
    }
    out
}

/// `_CPP_ELABORATED_KEYWORD_TAIL_RE` searched in the 64 bytes before
/// `start`: `class`/`struct`/`union`/`enum` then whitespace up to `start`.
fn after_elaborated_keyword(source: &[u8], start: usize) -> bool {
    let window = start.saturating_sub(64);
    let gap = source[window..start]
        .iter()
        .rev()
        .take_while(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        .count();
    if gap == 0 {
        return false;
    }
    let end = start - gap;
    ["class", "struct", "union", "enum"].iter().any(|k| {
        let k = k.as_bytes();
        end >= window + k.len()
            && &source[end - k.len()..end] == k
            && (end - k.len() == 0 || {
                let b = source[end - k.len() - 1];
                !(b.is_ascii_alphanumeric() || b == b'_')
            })
    })
}
pub fn cpp_string_tests(path: &Path, r: &mut Value) {
    let Ok(source) = read_source_text(path, false) else {
        return;
    };
    static RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?m)^[ \t]*(?:TEST_CASE|TEST_CASE_TEMPLATE|SCENARIO)\s*\(\s*"((?:[^"\\]|\\.)+)""#,
        )
        .unwrap()
    });
    let re = &*RE;
    let file = make_id([path.to_string_lossy().as_ref()]);
    let stem = file_stem(path);
    for cap in re.captures_iter(&source) {
        let name = &cap[1];
        let line = source[..cap.get(0).unwrap().start()]
            .bytes()
            .filter(|b| *b == b'\n')
            .count()
            + 1;
        let mut id = make_id([stem.as_str(), name]);
        if id == make_id([stem.as_str()]) {
            id = make_id([stem.as_str(), "test", format!("L{line}").as_str()]);
        }
        if arr(r, "nodes").iter().any(|n| n["id"] == id) {
            continue;
        }
        arr(r, "nodes").push(node(&id, &format!("\"{name}\""), path, line, "code"));
        arr(r, "edges").push(edge(&file, &id, "contains", path, line));
    }
}
/// `_resolve_rescued_specifier`: `(node_id, stub_source_file, resolved_file,
/// is_external)` for a regex-rescued import specifier, resolved the way the
/// AST import handler does. A bare or scoped specifier names a package:
/// `lodash/fp/map` is `lodash` and `@a/utils` stays distinct from `@b/utils`,
/// and for such an external the stub's source file is the package name.
pub fn rescued_specifier(
    path: &Path,
    raw: &str,
) -> Option<(String, String, Option<std::path::PathBuf>, bool)> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let resolved = if raw.starts_with('.') {
        // A ?query or #fragment is not part of the file, as for a static
        // import: a cache-busting `import('./app.js?v=1')` names app.js
        // (Graphify 0.9.129, #5907).
        let specifier = raw.split('#').next().unwrap_or("");
        let specifier = specifier.split('?').next().unwrap_or("");
        Some(js::resolve_js_import_path(&js::norm(
            &parent.join(specifier),
        )))
    } else {
        js::resolve_tsconfig_alias(
            raw,
            &js::load_tsconfig_aliases(parent),
            js::load_tsconfig_base_url(parent).as_deref(),
        )
        .map(|p| js::resolve_js_import_path(&p))
        .or_else(|| {
            if raw.starts_with("@/") {
                js::resolve_js_module_path(raw, Some(parent)).filter(|p| crate::inputs::is_file(p))
            } else {
                None
            }
        })
    };
    if let Some(p) = resolved {
        return Some((
            make_id([p.to_string_lossy().as_ref()]),
            p.to_string_lossy().into_owned(),
            crate::inputs::is_file(&p).then_some(p),
            false,
        ));
    }
    let parts = raw.split('/').collect::<Vec<_>>();
    let module = if raw.starts_with('@') && parts.len() >= 2 {
        parts[..2].join("/")
    } else {
        parts[0].to_string()
    };
    if module.is_empty() {
        return None;
    }
    Some((make_id([module.as_str()]), module, None, true))
}
/// `_emit_rescued_import`. An external stub is a module anchor (`type`
/// `module`, exempt from id disambiguation, so it collapses onto a manifest's
/// declaration of the same package) named by its package (#3084).
fn rescued_import(path: &Path, r: &mut Value, raw: &str, relation: &str) {
    let Some((id, source, target, external)) = rescued_specifier(path, raw) else {
        return;
    };
    let mut e = json!({"source":make_id([path.to_string_lossy().as_ref()]),"target":id,"relation":relation,"confidence":"EXTRACTED","source_file":path});
    if let Some(p) = target {
        e["target_file"] = json!(p);
    } else if !arr(r, "nodes").iter().any(|n| n["id"] == id) {
        let mut stub = json!({"id":id,"label":raw,"file_type":"code","source_file":source,"confidence":"EXTRACTED"});
        if external {
            stub["type"] = json!("module");
            stub["label"] = json!(source);
        }
        arr(r, "nodes").push(stub);
    }
    arr(r, "edges").push(e);
}
pub fn rescue_dynamic(path: &Path, r: &mut Value, type_only_imports: &BTreeSet<usize>) {
    let Ok(src) = read_source_text(path, false) else {
        return;
    };
    // The byte offsets in the read text (CRLF translated) of the `import`
    // types the TS repair blanked: not executable imports (Graphify 0.9.102).
    let mut type_only = BTreeSet::new();
    // An `import(...)` in a TypeScript type context of the original parse is
    // an import type too (Graphify 0.9.103, #4992).
    let mut type_only_imports = std::borrow::Cow::Borrowed(type_only_imports);
    let ext = effective_suffix(path).to_lowercase();
    if [".ts", ".tsx", ".mts", ".cts"].contains(&ext.as_str())
        && src.contains("import")
        && let Ok(raw) = read_source_bytes(path, false)
    {
        let found = ts_type_only_import_calls(&raw, ext == ".tsx");
        if !found.is_empty() {
            type_only_imports.to_mut().extend(found);
        }
    }
    if !type_only_imports.is_empty()
        && let Ok(raw) = read_source_bytes(path, false)
    {
        let (mut cursor, mut position) = (0, 0);
        for &offset in type_only_imports.iter() {
            if offset < cursor || raw.get(offset..offset + 6) != Some(b"import".as_slice()) {
                continue;
            }
            let segment = &raw[cursor..offset];
            let crlf = segment.windows(2).filter(|w| *w == b"\r\n").count();
            position += segment.len() - crlf;
            type_only.insert(position);
            cursor = offset;
        }
    }
    static RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"\bimport\s*\(\s*(?:'([^'\n]+)'|"([^"\n]+)"|`([^`$\n]+)`)\s*\)"#)
            .unwrap()
    });
    let re = &*RE;
    let file = make_id([path.to_string_lossy().as_ref()]);
    let mut ids = BTreeSet::new();
    let mut files = BTreeSet::new();
    for e in arr(r, "edges").iter() {
        if e["deferred"] == true && e["relation"] == "imports_from" && e["source"] == file {
            if let Some(id) = e["target"].as_str() {
                ids.insert(id.to_string());
            }
            if let Some(p) = e["target_file"].as_str() {
                files.insert(crate::extractors::resolution::resolved(Path::new(p)));
            }
        }
    }
    let mut seen = BTreeSet::new();
    for cap in re.captures_iter(&src) {
        let start = cap.get(0).unwrap().start();
        if type_only.contains(&start) {
            continue;
        }
        if src[src[..start].rfind('\n').map(|i| i + 1).unwrap_or(0)..start].contains("//") {
            continue;
        }
        let raw = (1..=3).find_map(|i| cap.get(i)).unwrap().as_str();
        let Some((id, _, p, _)) = rescued_specifier(path, raw) else {
            continue;
        };
        if ids.contains(&id)
            || ids.contains(&make_id(["ref", raw]))
            || p.as_ref()
                .is_some_and(|p| files.contains(&crate::extractors::resolution::resolved(p)))
        {
            continue;
        }
        let key = p
            .as_ref()
            .map(|p| {
                crate::extractors::resolution::resolved(p)
                    .to_string_lossy()
                    .into_owned()
            })
            .unwrap_or_else(|| raw.into());
        if seen.insert(key) {
            rescued_import(path, r, raw, "dynamic_import");
        }
    }
}
/// `_php_blank_unparsed_casts`: tree-sitter-php has no PHP 8.5 `(void)` cast
/// and cannot parse a cast applied directly to `match (...)`, so the statement
/// became an ERROR node and could lose its call (#4202). Each such cast outside
/// strings and comments is blanked to spaces, keeping every byte offset and
/// line. `None` when nothing was blanked. The patterns are upstream's bytes
/// regex: ASCII whitespace and ASCII case-insensitivity, anchored per `(`.
pub fn php_blank_unparsed_casts(source: &[u8]) -> Option<Vec<u8>> {
    const WS: &str = r"[\t\n\x0B\x0C\r ]";
    static VOID: LazyLock<regex::bytes::Regex> =
        LazyLock::new(|| regex::bytes::Regex::new(&format!(r"(?i-u)^\({WS}*void{WS}*\)")).unwrap());
    static CAST: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
        regex::bytes::Regex::new(&format!(
            r"(?i-u)^\({WS}*(?:string|int|integer|float|double|real|bool|boolean|array|object|binary){WS}*\)"
        ))
        .unwrap()
    });
    static MATCH: LazyLock<regex::bytes::Regex> =
        LazyLock::new(|| regex::bytes::Regex::new(&format!(r"(?i-u)^{WS}*match{WS}*\(")).unwrap());
    let mut casts = vec![];
    let mut i = 0;
    while i < source.len() {
        if source[i] == b'(' {
            let rest = &source[i..];
            let end = VOID.find(rest).map(|m| m.end()).or_else(|| {
                CAST.find(rest)
                    .filter(|m| MATCH.is_match(&rest[m.end()..]))
                    .map(|m| m.end())
            });
            if let Some(end) = end {
                casts.push(i..i + end);
                i += end;
                continue;
            }
        }
        i += 1;
    }
    if casts.is_empty() {
        return None;
    }
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&graphicle_tree_sitter_php::LANGUAGE_PHP.into())
        .ok()?;
    let tree = crate::extractors::base::parse_or_decline(&mut parser, source)?;
    let root = tree.root_node();
    const NON_CODE: [&str; 6] = [
        "comment",
        "string",
        "encapsed_string",
        "heredoc",
        "nowdoc",
        "text",
    ];
    let mut out = source.to_vec();
    let mut changed = false;
    for cast in casts {
        let mut node = root.descendant_for_byte_range(cast.start, cast.start + 1);
        while let Some(n) = node {
            if NON_CODE.contains(&n.kind()) {
                break;
            }
            node = n.parent();
        }
        if node.is_none() {
            for b in &mut out[cast] {
                if !matches!(*b, b'\r' | b'\n') {
                    *b = b' ';
                }
            }
            changed = true;
        }
    }
    changed.then_some(out)
}
/// `_csharp_string_opener`: at `i`, the end of a run of `$`/`@` prefixes, the
/// length of the quote run that opens a string there (0 for none), and whether
/// the prefixes made it interpolated and verbatim.
fn csharp_string_opener(source: &[u8], i: usize) -> (usize, usize, bool, bool) {
    let (mut j, mut interpolated, mut verbatim) = (i, false, false);
    while let Some(&b) = source.get(j) {
        match b {
            b'$' => interpolated = true,
            b'@' => verbatim = true,
            _ => break,
        }
        j += 1;
    }
    if source.get(j) != Some(&b'"') {
        return (j, 0, interpolated, verbatim);
    }
    let run = source[j..].iter().take_while(|&&b| b == b'"').count();
    (j, run, interpolated, verbatim)
}
/// A byte blanked: every byte but CR and LF becomes a space, so lines and
/// columns stay (Graphify 0.9.103).
fn csharp_blank_byte(b: u8) -> u8 {
    if matches!(b, b'\n' | b'\r') { b } else { b' ' }
}
/// `_csharp_token_end` (Graphify 0.9.103): the end (exclusive) of the
/// comment, char or string literal opening at `i`, or `i` when none does. A
/// line-bounded token (a `//` comment, a char literal, a regular string)
/// stops before its newline. The holes of an interpolated string are walked
/// as code, so a quote inside `{...}` does not end the string.
fn csharp_token_end(source: &[u8], i: usize) -> usize {
    csharp_token_end_at(source, i, 0)
}
/// [`csharp_token_end`] inside `depth` holes. The bytes are read before there
/// is a tree, so nothing else bounds how deep holes and strings nest
/// (`$"{$"{$"{`): past the depth limit of trees the rest of the file is the
/// string's.
fn csharp_token_end_at(source: &[u8], i: usize, depth: usize) -> usize {
    let n = source.len();
    if depth > crate::extractors::base::MAX_TREE_DEPTH {
        return n;
    }
    let at = |j: usize| source.get(j).copied();
    if source[i..].starts_with(b"//") {
        return find_bytes(source, b"\n", i).unwrap_or(n);
    }
    if source[i..].starts_with(b"/*") {
        return find_bytes(source, b"*/", i + 2).map_or(n, |end| end + 2);
    }
    if at(i) == Some(b'\'') {
        let mut j = i + 1;
        while j < n && !matches!(source[j], b'\'' | b'\n') {
            j += if source[j] == b'\\' { 2 } else { 1 };
        }
        return if at(j) == Some(b'\'') {
            j + 1
        } else {
            j.min(n)
        };
    }
    let (quote, run, interpolated, verbatim) = csharp_string_opener(source, i);
    if run == 0 {
        return i;
    }
    if run >= 3 {
        let quotes = vec![b'"'; run];
        return find_bytes(source, &quotes, quote + run).map_or(n, |end| end + run);
    }
    if run == 2 {
        return quote + 2;
    }
    let mut j = quote + 1;
    while j < n {
        let ch = source[j];
        // A doubled quote in a verbatim string, or an escape in a regular one.
        if (verbatim && source[j..].starts_with(b"\"\"")) || (ch == b'\\' && !verbatim) {
            j += 2;
        } else if ch == b'"' {
            return j + 1;
        } else if ch == b'\n' && !verbatim {
            return j;
        } else if interpolated && source[j..].starts_with(b"{{") {
            j += 2;
        } else if interpolated && ch == b'{' {
            let mut braces = 1i64;
            j += 1;
            while j < n && braces != 0 {
                let end = csharp_token_end_at(source, j, depth + 1);
                if end > j {
                    j = end;
                    continue;
                }
                match source[j] {
                    b'{' => braces += 1,
                    b'}' => braces -= 1,
                    _ => {}
                }
                j += 1;
            }
        } else {
            j += 1;
        }
    }
    n
}
/// `_csharp_branch_balanced`: `{}` and `()` of `src` each net to zero,
/// comments and literals skipped.
fn csharp_branch_balanced(src: &[u8]) -> bool {
    let (mut brace, mut paren) = (0i64, 0i64);
    let mut j = 0;
    while j < src.len() {
        let tok = csharp_token_end(src, j);
        if tok > j {
            j = tok;
            continue;
        }
        match src[j] {
            b'{' => brace += 1,
            b'}' => brace -= 1,
            b'(' => paren += 1,
            b')' => paren -= 1,
            _ => {}
        }
        j += 1;
    }
    brace == 0 && paren == 0
}
/// `_CSHARP_NOT_A_TYPE`: statement words that precede a name without
/// declaring it.
const CSHARP_NOT_A_TYPE: &[&[u8]] = &[
    b"return",
    b"new",
    b"await",
    b"throw",
    b"if",
    b"while",
    b"for",
    b"foreach",
    b"switch",
    b"case",
    b"using",
    b"lock",
    b"catch",
    b"when",
    b"is",
    b"as",
    b"in",
    b"out",
    b"ref",
    b"else",
    b"yield",
    b"nameof",
    b"typeof",
    b"sizeof",
    b"default",
    b"var",
    b"goto",
    b"fixed",
    b"checked",
    b"unchecked",
    b"and",
    b"or",
    b"not",
];
static CSHARP_MEMBER_DECL: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    regex::bytes::Regex::new(
        r"(?-u)([A-Za-z_][A-Za-z0-9_]*|[>\]?*])\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?:<[^<>(){};]*>)?\s*(\(|\{|=>)",
    )
    .unwrap()
});
/// `_csharp_branch_member_sigs`: `(name, arity)` of the members a branch
/// declares at its own brace depth. A heuristic, not a parse: a name after a
/// type-like token and before `(` (arity = top-level commas + 1, 0 for `()`)
/// or `{`/`=>` (a property or type, arity -1). Both branches of a group sit
/// at one place in the file, so a shared signature is one member declared
/// twice.
fn csharp_branch_member_sigs(src: &[u8]) -> BTreeSet<(Vec<u8>, i64)> {
    // Comments and literals are masked so they never look like code.
    let mut code = src.to_vec();
    let mut j = 0;
    while j < src.len() {
        let tok = csharp_token_end(src, j);
        if tok > j {
            for b in &mut code[j..tok] {
                *b = csharp_blank_byte(*b);
            }
            j = tok;
        } else {
            j += 1;
        }
    }
    let mut depth_at = Vec::with_capacity(code.len());
    let mut d = 0i64;
    for &ch in &code {
        depth_at.push(d);
        match ch {
            b'{' => d += 1,
            b'}' => d -= 1,
            _ => {}
        }
    }
    let mut sigs = BTreeSet::new();
    for m in CSHARP_MEMBER_DECL.captures_iter(&code) {
        let (kind, name, open) = (m.get(1).unwrap(), m.get(2).unwrap(), m.get(3).unwrap());
        if depth_at[name.start()] != 0 || CSHARP_NOT_A_TYPE.contains(&kind.as_bytes()) {
            continue;
        }
        let name = name.as_bytes().to_vec();
        if open.as_bytes() != b"(" {
            sigs.insert((name, -1));
            continue;
        }
        let mut k = open.end();
        let (mut level, mut angle, mut commas, mut empty) = (1i64, 0i64, 0i64, true);
        while k < code.len() && level != 0 {
            let c = code[k];
            match c {
                b'(' | b'[' | b'{' => level += 1,
                b')' | b']' | b'}' => level -= 1,
                b'<' => angle += 1,
                b'>' => angle = (angle - 1).max(0),
                b',' if level == 1 && angle == 0 => commas += 1,
                _ => {}
            }
            if level != 0 && !matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
                empty = false;
            }
            k += 1;
        }
        sigs.insert((name, if empty { 0 } else { commas + 1 }));
    }
    sigs
}
/// `_blank_csharp_preprocessor` (Graphify 0.9.103): C# preprocessor
/// directives and the `#if` branches that derail the parse, blanked, or
/// `None` when the file has no directive. tree-sitter-c-sharp parses every
/// branch in place, and its recovery around a directive can close the
/// enclosing class early, so later members lose their type owner, their
/// field typing and their calls.
///
/// Every directive line (`#if`, `#elif`, `#else`, `#endif`, and `#region`,
/// `#pragma`, `#nullable`, `#define`, ...) is blanked. The first branch of
/// each `#if` group is kept; a later `#elif`/`#else` branch is kept too
/// (#2631) unless its `{}` or `()` do not net to zero on their own, or it
/// declares a member (name and arity) a kept branch of the group declares.
/// Nested groups are decided first. Length preserving: removed bytes become
/// spaces and CR/LF stay, so every byte keeps its line and column. A `#` line
/// inside a comment or a multi-line string is no directive.
pub fn blank_csharp_preprocessor(source: &[u8]) -> Option<Vec<u8>> {
    let n = source.len();
    // (line start, line end, keyword) of every directive line.
    let mut directives: Vec<(usize, usize, &[u8])> = Vec::new();
    let mut i = 0;
    while i < n {
        let mut p = i;
        while p < n && matches!(source[p], b' ' | b'\t' | 0x0b | 0x0c) {
            p += 1;
        }
        if source.get(p) == Some(&b'#') {
            let end = find_bytes(source, b"\n", p).unwrap_or(n);
            let mut k = p + 1;
            while k < end && matches!(source[k], b' ' | b'\t') {
                k += 1;
            }
            let mut w = k;
            while w < end && source[w].is_ascii_alphabetic() {
                w += 1;
            }
            directives.push((i, end, &source[k..w]));
            i = end + 1;
            continue;
        }
        // The line walked as code; a comment or string may run past its end.
        let mut j = p;
        while j < n {
            let ch = source[j];
            if ch == b'\n' {
                break;
            }
            let end = csharp_token_end(source, j);
            if end > j {
                j = end;
            } else if matches!(ch, b'$' | b'@') {
                j = (j + 1).max(csharp_string_opener(source, j).0);
            } else {
                j += 1;
            }
        }
        i = j + 1;
    }
    if directives.is_empty() {
        return None;
    }
    let mut out = source.to_vec();
    let blank = |out: &mut Vec<u8>, start: usize, end: usize| {
        for (o, &b) in out[start..end].iter_mut().zip(&source[start..end]) {
            *o = csharp_blank_byte(b);
        }
    };
    // Decides the branches of one closed group: `heads` are the (start, end)
    // of its `#if` and each `#elif`/`#else`.
    let close = |out: &mut Vec<u8>, heads: &[(usize, usize)], endif_start: usize| {
        let bodies: Vec<(usize, usize)> = (0..heads.len())
            .map(|k| (heads[k].1, heads.get(k + 1).map_or(endif_start, |h| h.0)))
            .collect();
        let mut kept: Vec<usize> = Vec::new();
        for (k, &(start, end)) in bodies.iter().enumerate() {
            let keep = k == 0 || {
                let body = &out[start..end];
                csharp_branch_balanced(body) && {
                    let sigs = csharp_branch_member_sigs(body);
                    !kept.iter().any(|&o| {
                        let (s, e) = bodies[o];
                        !sigs.is_disjoint(&csharp_branch_member_sigs(&out[s..e]))
                    })
                }
            };
            if keep {
                kept.push(k);
            } else {
                blank(out, start, end);
            }
        }
    };
    let mut stack: Vec<Vec<(usize, usize)>> = Vec::new();
    for &(start, end, word) in &directives {
        blank(&mut out, start, end);
        match word {
            b"if" => stack.push(vec![(start, end)]),
            b"elif" | b"else" if !stack.is_empty() => stack.last_mut().unwrap().push((start, end)),
            b"endif" => {
                if let Some(heads) = stack.pop() {
                    close(&mut out, &heads, start);
                }
            }
            _ => {}
        }
    }
    // An unterminated `#if` runs to the end of the file.
    while let Some(heads) = stack.pop() {
        close(&mut out, &heads, n);
    }
    Some(out)
}
fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}
/// `_csharp_broken_escape_offsets`: offsets of the `""` escape that ends a
/// verbatim interpolated string right after an interpolation hole (`}""` then
/// the terminator), the one spelling tree-sitter-c-sharp 0.23.5 rejects
/// (#3376). One pass over the file, so a `$@"` inside a comment, a char
/// literal or another string is never taken for code.
fn csharp_broken_escape_offsets(source: &[u8]) -> Vec<usize> {
    let n = source.len();
    let mut offsets = vec![];
    let mut i = 0;
    while i < n {
        if source[i..].starts_with(b"//") {
            i = find_bytes(source, b"\n", i).map_or(n, |nl| nl + 1);
            continue;
        }
        if source[i..].starts_with(b"/*") {
            i = find_bytes(source, b"*/", i + 2).map_or(n, |end| end + 2);
            continue;
        }
        if source[i] == b'\'' {
            let mut j = i + 1;
            while j < n {
                if source[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if matches!(source[j], b'\'' | b'\n') {
                    break;
                }
                j += 1;
            }
            i = j + 1;
            continue;
        }
        let (quote, run, interpolated, verbatim) = csharp_string_opener(source, i);
        if run == 0 {
            // Resume after the `$`/`@` run: re-walking it from every offset
            // would make a malformed file quadratic.
            i = if quote > i { quote } else { i + 1 };
            continue;
        }
        if run >= 3 {
            // A raw string literal closes with a quote run of the same length.
            i = find_bytes(source, &source[quote..quote + run], quote + run).map_or(n, |e| e + run);
            continue;
        }
        if run == 2 {
            i = quote + 2;
            continue;
        }
        let mut j = quote + 1;
        if verbatim {
            while j < n {
                if source[j..].starts_with(b"\"\"") {
                    j += 2;
                    continue;
                }
                if source[j] == b'"' {
                    break;
                }
                j += 1;
            }
            if j < n
                && interpolated
                && j > quote + 2
                && &source[j - 2..j] == b"\"\""
                && source[j - 3] == b'}'
            {
                offsets.push(j - 2);
            }
        } else {
            while j < n {
                if source[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if matches!(source[j], b'"' | b'\n') {
                    break;
                }
                j += 1;
            }
        }
        i = j + 1;
    }
    offsets
}
/// `_normalize_csharp_verbatim_interpolation`: overwrite with two spaces the
/// `""` escape of each verbatim interpolated string that ends `}""` + `"`,
/// which is valid C# but rejected by tree-sitter-c-sharp 0.23.5, the newest
/// release (#3376). Length preserving, so locations hold; the interpolation
/// hole is kept. `None` unless the file has such a string, fails to parse, and
/// parses cleanly once masked (the cheap scan runs before the parses, which
/// gives the same answer as upstream's parse-first order).
/// Contextual keywords the pinned C# grammar reads as keywords where C#
/// reads a plain name (Graphify 0.9.118, #5043).
const CSHARP_CONTEXTUAL_NAMES: [&[u8]; 6] = [
    b"partial",
    b"required",
    b"async",
    b"nint",
    b"nuint",
    b"with",
];
const CSHARP_ASSIGNMENT_OPERATORS: [&[u8]; 13] = [
    b"<<=", b">>=", b"??=", b"+=", b"-=", b"*=", b"/=", b"%=", b"&=", b"|=", b"^=", b"++", b"--",
];
/// What can follow one of those words only when it is a name.
const CSHARP_NAME_FOLLOWERS: &[u8] = b"=+-*/%&|^<>!?.[;,)]}:";
fn csharp_word_byte(b: u8) -> bool {
    b >= 0x80 || b == b'_' || b == b'@' || b.is_ascii_alphanumeric()
}
/// `_csharp_used_as_name`: whether the contextual keyword at
/// `source[start..stop]` stands where only a name can.
fn csharp_used_as_name(source: &[u8], start: usize, stop: usize) -> bool {
    let n = source.len();
    let mut j = stop;
    while j < n {
        if b" \t\r\n".contains(&source[j]) {
            j += 1;
        } else if source[j..].starts_with(b"//") || source[j..].starts_with(b"/*") {
            j = csharp_token_end(source, j);
        } else {
            break;
        }
    }
    if j >= n || source[j..].starts_with(b"=>") {
        return false;
    }
    if matches!(&source[start..stop], b"nint" | b"nuint") {
        // Type keywords too: only an assignment to the name qualifies.
        return CSHARP_ASSIGNMENT_OPERATORS
            .iter()
            .any(|op| source[j..].starts_with(op))
            || source[j] == b'=';
    }
    if !CSHARP_NAME_FOLLOWERS.contains(&source[j]) {
        return false;
    }
    // `obj.partial` is a member access the grammar already reads as a name.
    let mut k = start;
    while k > 0 && b" \t\r\n".contains(&source[k - 1]) {
        k -= 1;
    }
    k == 0 || source[k - 1] != b'.'
}
/// `_csharp_contextual_name_offsets`: the offsets of those keywords standing
/// where only a name can, outside comments, char literals and strings.
fn csharp_contextual_name_offsets(source: &[u8]) -> Vec<usize> {
    let mut offsets = vec![];
    let n = source.len();
    let mut i = 0;
    while i < n {
        let end = csharp_token_end(source, i);
        if end > i {
            i = end;
            continue;
        }
        if !csharp_word_byte(source[i]) {
            i += 1;
            continue;
        }
        let mut stop = i + 1;
        while stop < n && csharp_word_byte(source[stop]) {
            stop += 1;
        }
        if CSHARP_CONTEXTUAL_NAMES.contains(&&source[i..stop])
            && csharp_used_as_name(source, i, stop)
        {
            offsets.push(i);
        }
        i = stop;
    }
    offsets
}
/// `_escape_csharp_contextual_names` (Graphify 0.9.118, #5043): a file that
/// fails to parse has each such name rewritten to `@name` (the same
/// identifier to the compiler, a name to the grammar), the `@` taking the
/// place of a blank next to it so every line and column holds. All
/// occurrences of one word move together; a word the parse does not need is
/// restored. `None` unless the rewrite clears every error.
pub fn escape_csharp_contextual_names(source: &[u8]) -> Option<Vec<u8>> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_c_sharp::LANGUAGE.into())
        .ok()?;
    let mut has_error = |bytes: &[u8]| {
        crate::extractors::base::parse(&mut parser, bytes).is_none_or(|t| t.root_node().has_error())
    };
    if !has_error(source) {
        return None;
    }
    type Spans = Vec<(usize, usize, Vec<u8>)>;
    let mut by_word: Vec<(&[u8], Spans)> = vec![];
    for start in csharp_contextual_name_offsets(source) {
        let mut stop = start;
        while stop < source.len() && source[stop].is_ascii_lowercase() {
            stop += 1;
        }
        let word = &source[start..stop];
        let mut escaped = b"@".to_vec();
        escaped.extend_from_slice(word);
        let span = if matches!(source.get(stop), Some(b' ' | b'\t')) {
            (start, stop + 1, escaped)
        } else if start > 0 && matches!(source[start - 1], b' ' | b'\t') {
            (start - 1, stop, escaped)
        } else {
            continue;
        };
        match by_word.iter_mut().find(|(w, _)| *w == word) {
            Some((_, spans)) => spans.push(span),
            None => by_word.push((word, vec![span])),
        }
    }
    if by_word.is_empty() {
        return None;
    }
    let mut out = source.to_vec();
    for (_, spans) in &by_word {
        for (lo, hi, escaped) in spans {
            out[*lo..*hi].copy_from_slice(escaped);
        }
    }
    if has_error(&out) {
        return None;
    }
    for (_, spans) in &by_word {
        for (lo, hi, _) in spans {
            out[*lo..*hi].copy_from_slice(&source[*lo..*hi]);
        }
        if has_error(&out) {
            for (lo, hi, escaped) in spans {
                out[*lo..*hi].copy_from_slice(escaped);
            }
        }
    }
    Some(out)
}
pub fn normalize_csharp_verbatim_interpolation(source: &[u8]) -> Option<Vec<u8>> {
    let offsets = csharp_broken_escape_offsets(source);
    if offsets.is_empty() {
        return None;
    }
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_c_sharp::LANGUAGE.into())
        .ok()?;
    if !crate::extractors::base::parse(&mut parser, source)?
        .root_node()
        .has_error()
    {
        return None;
    }
    let mut masked = source.to_vec();
    for start in offsets {
        masked[start..start + 2].fill(b' ');
    }
    (!crate::extractors::base::parse(&mut parser, &masked)?
        .root_node()
        .has_error())
    .then_some(masked)
}
/// `_ejs_mask_non_script`: blank an EJS template down to the JavaScript a
/// parser can read. Code tags (`<% %>`, `<%_ %>`) and JS `<script>` bodies are
/// kept; markup, `<%# %>` comments, the tag delimiters and `<%%` literals become
/// spaces, with `\r`/`\n` kept so lines still match. An output tag (`<%= %>`,
/// `<%- %>`) inside kept JS becomes one `0` padded with spaces, so
/// `const x = <%- data %>;` still parses. Upstream works per code point; the
/// marks here are per byte, and every boundary is an ASCII delimiter or a
/// regex match edge, so each character's bytes share one mark. A script's
/// `type` is read with the reviewed attribute parser the Svelte and Astro
/// maskers share, upstream's shared pattern.
pub fn ejs_mask_non_script(src: &str) -> String {
    static SCRIPT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?i)<script\b((?:"[^"]*"|'[^']*'|[^>"'])*)>([\s\S]*?)</script\s*>"#)
            .unwrap()
    });
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut keep = vec![false; n];
    let mut neutralize = vec![false; n];
    for c in SCRIPT.captures_iter(src) {
        if !astro_script_is_javascript(&c[1]) {
            continue;
        }
        keep[c.get(2).unwrap().range()].fill(true);
    }
    let mut i = 0;
    while let Some(j) = find_bytes(bytes, b"<%", i) {
        if bytes.get(j + 2) == Some(&b'%') {
            // `<%%`: a literal `<%`.
            keep[j..(j + 3).min(n)].fill(false);
            i = j + 3;
            continue;
        }
        let marker = bytes.get(j + 2).copied();
        let Some(close) = find_bytes(bytes, b"%>", j + 2) else {
            break;
        };
        // The delimiters are never JS, even inside a `<script>` body.
        for p in [j, j + 1, close, close + 1] {
            if p < n {
                keep[p] = false;
            }
        }
        match marker {
            Some(b'=' | b'-') => {
                for p in j + 2..close {
                    if keep[p] {
                        neutralize[p] = true;
                    }
                }
            }
            Some(b'#') => keep[j..close + 2].fill(false),
            _ => {
                // A code tag: its body is JS (`<%_` drops its slurp marker).
                let body = if marker == Some(b'_') {
                    keep[j + 2] = false;
                    j + 3
                } else {
                    j + 2
                };
                if body < close {
                    keep[body..close].fill(true);
                }
            }
        }
        i = close + 2;
    }
    let mut out = String::with_capacity(n);
    let mut in_output = false;
    for (p, ch) in src.char_indices() {
        if ch == '\r' || ch == '\n' {
            out.push(ch);
            in_output = false;
        } else if !keep[p] {
            out.push(' ');
            in_output = false;
        } else if neutralize[p] {
            out.push(if in_output { ' ' } else { '0' });
            in_output = true;
        } else {
            out.push(ch);
            in_output = false;
        }
    }
    out
}
/// `_emit_ejs_include`: the template-composition edge of
/// `<%- include('partial') %>`, probed relative to the including template the
/// way EJS resolves it. A hit is stamped with `target_file` for the
/// canonicalisation pass; an unresolved (views-root or bare) include keeps a
/// stub so the edge is never dropped.
fn ejs_include(path: &Path, r: &mut Value, raw: &str, line: usize) {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let resolved = js::resolve_js_import_path(&js::norm(&parent.join(raw)));
    let mut e = json!({"source":make_id([path.to_string_lossy().as_ref()]),"relation":"includes","confidence":"EXTRACTED","source_file":path,"source_location":format!("L{line}")});
    if crate::inputs::is_file(&resolved) {
        e["target"] = json!(make_id([resolved.to_string_lossy().as_ref()]));
        e["target_file"] = json!(resolved);
    } else {
        let id = make_id([raw]);
        if !arr(r, "nodes").iter().any(|n| n["id"] == id) {
            arr(r, "nodes").push(json!({"id":id,"label":raw,"file_type":"code","source_file":path,"source_location":format!("L{line}"),"confidence":"EXTRACTED"}));
        }
        e["target"] = json!(id);
    }
    arr(r, "edges").push(e);
}
pub fn php_mask_to_script_blocks(src: &str) -> (String, bool) {
    static RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?i)<script\b(?:"[^"]*"|'[^']*'|[^>"'])*>([\s\S]*?)</script\s*>"#)
            .unwrap()
    });
    let re = &*RE;
    let mut out = String::new();
    let mut pos = 0;
    let mut any = false;
    for c in re.captures_iter(src) {
        any = true;
        let body = c.get(1).unwrap();
        let whole = c.get(0).unwrap();
        out.push_str(&blank_text(&src[pos..body.start()]));
        out.push_str(body.as_str());
        out.push_str(&blank_text(&src[body.end()..whole.end()]));
        pos = whole.end();
    }
    if !any {
        return (src.into(), false);
    }
    out.push_str(&blank_text(&src[pos..]));
    (out, true)
}
fn astro_script_is_javascript(attributes: &str) -> bool {
    static ATTRIBUTE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"([^\s=/>"']+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?"#).unwrap()
    });
    for attribute in ATTRIBUTE.captures_iter(attributes) {
        if attribute[1].eq_ignore_ascii_case("type") {
            // HTML keeps the first occurrence of a duplicate attribute.
            let value = (2..=4)
                .find_map(|i| attribute.get(i))
                .map_or("", |m| m.as_str())
                .trim();
            return ["", "module", "text/javascript", "application/javascript"]
                .iter()
                .any(|allowed| value.eq_ignore_ascii_case(allowed));
        }
    }
    true
}

/// `_astro_mask_non_script`: blank everything in a `.astro` file except the
/// frontmatter and JS `<script>` bodies, keeping `\r`/`\n` so AST locations
/// still match the original file. Scripts with a non-JS `type` are blanked too.
/// The reviewed 0.9.73 adaptation parses complete attributes: quoted JS types
/// survive, and `data-type` or an attribute's contents cannot masquerade as `type`.
pub fn astro_mask_non_script(src: &str) -> String {
    static FRONTMATTER: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\A\s*---[^\S\r\n]*\r?\n([\s\S]*?)\r?\n---").unwrap());
    static SCRIPT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?i)<script\b((?:"[^"]*"|'[^']*'|[^>"'])*)>([\s\S]*?)</script\s*>"#)
            .unwrap()
    });
    let mut keep = vec![];
    let mut from = 0;
    if let Some(c) = FRONTMATTER.captures(src) {
        let body = c.get(1).unwrap();
        keep.push((body.start(), body.end()));
        from = c.get(0).unwrap().end();
    }
    for c in SCRIPT.captures_iter(&src[from..]) {
        if astro_script_is_javascript(&c[1]) {
            let body = c.get(2).unwrap();
            keep.push((from + body.start(), from + body.end()));
        }
    }
    let mut out = String::with_capacity(src.len());
    let mut regions = keep.into_iter().peekable();
    let mut closing = 0;
    for (i, ch) in src.char_indices() {
        while regions.next_if(|&(_, end)| end < i).is_some() {}
        match regions.peek() {
            Some(&(start, end)) if start <= i && i < end => out.push(ch),
            _ if ch == '\r' || ch == '\n' => out.push(ch),
            // Terminate the region in place of the closing `</sc`, as the
            // Svelte masker does (0.9.77, #4072): U+2028 ends a trailing `//`
            // comment without adding a line, `;` ends the statement, and the
            // two fill the 4 bytes they replace. Frontmatter ends at a kept
            // newline and needs no terminator.
            Some(&(_, end)) if end == i => {
                out.push_str("\u{2028};");
                closing = 3;
            }
            _ if closing > 0 => closing -= 1,
            _ => out.push(' '),
        }
    }
    out
}
/// `_svelte_mask_non_script`: blank everything in a `.svelte` file except JS
/// `<script>` bodies, keeping `\r`/`\n` so AST locations still match the
/// original file. Returns the masked source and the first JS block's declared
/// `lang`. `<script module>` / `<script context="module">` blocks are kept with
/// the instance block; scripts with a non-JS `type` are blanked (#3928). The
/// `type` test is the reviewed attribute parser [`astro_script_is_javascript`]
/// shared with the Astro masker, as upstream shares its pattern.
pub fn svelte_mask_non_script(src: &str) -> (String, Option<String>) {
    static SCRIPT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?i)<script\b((?:"[^"]*"|'[^']*'|[^>"'])*)>([\s\S]*?)</script\s*>"#)
            .unwrap()
    });
    static LANG: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#"(?i)\blang\s*=\s*['"]?([A-Za-z]+)['"]?"#).unwrap());
    let mut keep = vec![];
    let mut lang = None;
    for c in SCRIPT.captures_iter(src) {
        if !astro_script_is_javascript(&c[1]) {
            continue;
        }
        let body = c.get(2).unwrap();
        keep.push((body.start(), body.end()));
        if lang.is_none() {
            lang = LANG.captures(&c[1]).map(|l| l[1].to_lowercase());
        }
    }
    let mut out = String::with_capacity(src.len());
    let mut regions = keep.into_iter().peekable();
    let mut closing = 0;
    for (i, ch) in src.char_indices() {
        while regions.next_if(|&(_, end)| end < i).is_some() {}
        match regions.peek() {
            Some(&(start, end)) if start <= i && i < end => out.push(ch),
            // Terminate the region in place of the closing `</sc`: U+2028 is a
            // JS line terminator, so it ends a trailing `//` comment that would
            // otherwise swallow a second block on the same line, and the `;`
            // ends the statement. It is not a newline, so line numbers hold,
            // and U+2028 plus `;` are 4 UTF-8 bytes, like the 4 they replace.
            Some(&(_, end)) if end == i => {
                out.push_str("\u{2028};");
                closing = 3;
            }
            _ if closing > 0 => closing -= 1,
            _ if ch == '\r' || ch == '\n' => out.push(ch),
            _ => out.push(' '),
        }
    }
    (out, lang)
}
pub fn spock_fallback(path: &Path, r: &Value) -> Value {
    let Ok(source) = read_source_text(path, false) else {
        return r.clone();
    };
    let file = make_id([path.to_string_lossy().as_ref()]);
    let mut out = json!({"nodes":r["nodes"].as_array().into_iter().flatten().filter(|n|n["label"].as_str()==path.file_name().and_then(|s|s.to_str())).take(1).cloned().collect::<Vec<_>>(),"edges":r["edges"].as_array().into_iter().flatten().filter(|e|e["context"]=="import").cloned().collect::<Vec<_>>()});
    if arr(&mut out, "nodes").is_empty() {
        arr(&mut out, "nodes").push(node(
            &file,
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .as_ref(),
            path,
            1,
            "code",
        ));
    }
    static CLASS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^\s*(?:[\w@]+\s+)*class\s+(\w+)").unwrap());
    static FEATURE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#"^\s*def\s+(?:"([^"]+)"|'([^']+)')\s*\("#).unwrap());
    static METHOD: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^\s*def\s+(\w+)\s*\(").unwrap());
    let (class, feature, method) = (&*CLASS, &*FEATURE, &*METHOD);
    let mut owner = String::new();
    for (i, line) in source.lines().enumerate() {
        if let Some(c) = class.captures(line) {
            owner = make_id([file_stem(path).as_str(), &c[1]]);
            arr(&mut out, "nodes").push(node(&owner, &c[1], path, i + 1, "code"));
            arr(&mut out, "edges").push(edge(&file, &owner, "contains", path, i + 1));
            continue;
        }
        if owner.is_empty() {
            continue;
        }
        let (name, label) = if let Some(c) = feature.captures(line) {
            let n = c.get(1).or_else(|| c.get(2)).unwrap().as_str().to_string();
            (n.clone(), format!("\"{n}\""))
        } else if let Some(c) = method.captures(line) {
            let n = c[1].to_string();
            if ["if", "while", "for", "switch", "catch"].contains(&n.as_str()) {
                continue;
            }
            (n.clone(), format!(".{n}()"))
        } else {
            continue;
        };
        let id = make_id([owner.as_str(), name.as_str()]);
        if !arr(&mut out, "nodes").iter().any(|n| n["id"] == id) {
            arr(&mut out, "nodes").push(node(&id, &label, path, i + 1, "code"));
        }
        arr(&mut out, "edges").push(edge(&owner, &id, "method", path, i + 1));
    }
    out
}
/// `rcfile.effective_suffix`: the suffix a file is extracted as, after the
/// project's `.graphifyrc` language overrides (#2961, 0.9.87), with its case
/// kept ([`crate::rcfile::effective_suffix`]). The JS/TS, OCaml and Robot entry
/// points route through here.
pub fn effective_suffix(path: &Path) -> String {
    crate::rcfile::effective_suffix(path)
}
/// The TS grammar's input for `.ts`-family sources: `export type *` blanked
/// (#3942), then syntactic `import(...)` type arguments rewritten; `None` when
/// neither changed anything, so the engine reads the file itself.
fn normalize_ts(source: &[u8], tsx: bool) -> Option<Vec<u8>> {
    let star = normalize_ts_export_type_star(source);
    normalize_ts_import_types(star.as_deref().unwrap_or(source), tsx).or(star)
}
/// Modifier kinds tree-sitter-swift reads a contextual-modifier identifier
/// as (`_SWIFT_ERROR_MODIFIER_TYPES`, Graphify 0.9.124).
const SWIFT_ERROR_MODIFIER_TYPES: &[&str] = &[
    "function_modifier",
    "property_modifier",
    "inheritance_modifier",
    "ownership_modifier",
    "member_modifier",
    "visibility_modifier",
    "mutation_modifier",
    "prefix",
    "postfix",
    "infix",
    "open",
    "final",
    "public",
    "private",
    "internal",
    "fileprivate",
    "package",
    "distributed",
    "required",
    "convenience",
    "weak",
    "unowned",
    "mutating",
    "nonmutating",
    "override",
    "optional",
    "dynamic",
    "nonisolated",
    "isolated",
    "static",
    "class",
    "inout",
    "lazy",
    "indirect",
];
/// `_swift_in_switch_context`: inside a switch, also a broken switch parse
/// whose `switch` token or `switch_entry` is a direct child of an ancestor.
fn swift_in_switch_context(node: tree_sitter::Node<'_>) -> bool {
    let mut current = Some(node);
    while let Some(n) = current {
        if matches!(n.kind(), "switch_statement" | "switch_entry") {
            return true;
        }
        let mut cursor = n.walk();
        if n.children(&mut cursor)
            .any(|c| matches!(c.kind(), "switch_statement" | "switch_entry" | "switch"))
        {
            return true;
        }
        current = n.parent();
    }
    false
}
/// `_normalize_kotlin_explicit_backing_fields` (Graphify 0.9.132, #6181):
/// the bundled Kotlin grammar predates explicit backing fields (Kotlin 2.2):
/// `val state: StateFlow<S>` followed by `field = MutableStateFlow(S())`
/// collapses into an ERROR region that can swallow the rest of the file.
/// Blanking the `field` keyword (spaces, so positions hold) on the lines an
/// ERROR region covers turns it into a plain initialized property. The
/// rewrite is kept only when the whole file then parses cleanly; a `field`
/// assignment inside a custom accessor, which parses, is never touched.
pub fn normalize_kotlin_explicit_backing_fields(source: &[u8]) -> Option<Vec<u8>> {
    static BACKING_FIELD: LazyLock<regex::bytes::Regex> =
        LazyLock::new(|| regex::bytes::Regex::new(r"^([ \t]*)field([ \t]*=)").unwrap());
    // Without such a line there is nothing to rewrite, so the file is not
    // parsed here on top of the extraction's own parse.
    if !source
        .split(|b| *b == b'\n')
        .any(|line| BACKING_FIELD.is_match(line))
    {
        return None;
    }
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&graphicle_tree_sitter_kotlin::LANGUAGE.into())
        .ok()?;
    let original = crate::extractors::base::parse_or_decline(&mut parser, source)?;
    if !original.root_node().has_error() {
        return None;
    }
    // The (first, last) 0-based lines each ERROR node covers.
    let mut error_lines = BTreeSet::new();
    let mut stack = vec![original.root_node()];
    while let Some(n) = stack.pop() {
        if n.kind() == "ERROR" {
            error_lines.extend(n.start_position().row..=n.end_position().row);
            continue;
        }
        let mut cursor = n.walk();
        stack.extend(n.children(&mut cursor));
    }
    if error_lines.is_empty() {
        return None;
    }
    let mut lines = source
        .split(|b| *b == b'\n')
        .map(<[u8]>::to_vec)
        .collect::<Vec<_>>();
    let mut changed = false;
    for (i, line) in lines.iter_mut().enumerate() {
        if !error_lines.contains(&i) {
            continue;
        }
        if let Some(indent) = BACKING_FIELD.captures(line).and_then(|c| c.get(1)) {
            let at = indent.end();
            line[at..at + 5].copy_from_slice(b"     ");
            changed = true;
        }
    }
    if !changed {
        return None;
    }
    let fixed = lines.join(&b'\n');
    let tree = crate::extractors::base::parse_or_decline(&mut parser, &fixed)?;
    (!tree.root_node().has_error()).then_some(fixed)
}
/// `_normalize_swift_switch_modifier_idents` (Graphify 0.9.124, #5641,
/// #5006): tree-sitter-swift reads a contextual-modifier identifier used as
/// a value in a `switch` case (`return prefix + "a"`) as a declaration
/// modifier, and the switch collapses into ERROR nodes. Each such modifier
/// under an ERROR in a switch context is wrapped in parentheses; the
/// rewrite is returned only when the whole file then parses cleanly.
/// Lines are kept (the parentheses are inserted within the line).
pub fn normalize_swift_switch_modifier_idents(source: &[u8]) -> Option<Vec<u8>> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_swift::LANGUAGE.into())
        .ok()?;
    let original = crate::extractors::base::parse_or_decline(&mut parser, source)?;
    if !original.root_node().has_error() {
        return None;
    }
    let mut spans = swift_switch_modifier_ranges(original.root_node(), source);
    if spans.is_empty() {
        return None;
    }
    spans.sort_by_key(|s| std::cmp::Reverse(s.0));
    let mut fixed = source.to_vec();
    for (start, end) in spans {
        fixed.insert(end, b')');
        fixed.insert(start, b'(');
    }
    let tree = crate::extractors::base::parse_or_decline(&mut parser, &fixed)?;
    (!tree.root_node().has_error()).then_some(fixed)
}
/// `_swift_switch_modifier_ranges`: byte ranges of modifier tokens under
/// ERROR nodes in a switch context, each once.
pub fn swift_switch_modifier_ranges(
    root: tree_sitter::Node<'_>,
    source: &[u8],
) -> Vec<(usize, usize)> {
    let mut spans: Vec<(usize, usize)> = vec![];
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        crate::extractors::base::in_time();
        if n.parent().is_some_and(|p| p.kind() == "ERROR")
            && (n.kind().ends_with("_modifier") || SWIFT_ERROR_MODIFIER_TYPES.contains(&n.kind()))
            && swift_in_switch_context(n)
        {
            let (start, end) = (n.start_byte(), n.end_byte());
            if start < end
                && end <= source.len()
                && !source[start..end].iter().all(u8::is_ascii_whitespace)
                && !spans.contains(&(start, end))
            {
                spans.push((start, end));
            }
        }
        let mut cursor = n.walk();
        let kids: Vec<_> = n.children(&mut cursor).collect();
        stack.extend(kids.into_iter().rev());
    }
    spans
}
pub fn extract_language(path: &Path, language: &str) -> Value {
    let language = language.to_uppercase();
    let mut source = None;
    let mut lang = language.as_str();
    // The text an SFC/template wrapper read for its own regex passes.
    let mut text = None;
    // Byte offsets of `import("m")` types the TS repair blanked (0.9.102).
    let mut type_only_imports: BTreeSet<usize> = BTreeSet::new();
    let read_error =
        |e: std::io::Error| json!({"nodes":[],"edges":[],"error":io_compat::read_error(&e, path)});
    if language == "JS" {
        let ext = effective_suffix(path).to_lowercase();
        lang = if ext == ".tsx" {
            "TSX"
        } else if [".ts", ".mts", ".cts"].contains(&ext.as_str()) {
            "TS"
        } else {
            "JS"
        };
        if lang != "JS"
            && let Ok(s) = read_source_bytes(path, true)
        {
            source = normalize_ts(&s, lang == "TSX");
            // An `import("m")` the import-type repair blanked is an import
            // type, no executable import (Graphify 0.9.103, #4992). The
            // repairs blank in place, so offsets match the original.
            if let Some(normalized) = &source {
                type_only_imports.extend(blanked_import_calls(&s, normalized));
            }
            // Typed tagged templates and import-qualified annotations
            // (Graphify 0.9.102); a blanked `import("m")` type is no
            // executable import for the dynamic-import rescue.
            let working = source.as_deref().unwrap_or(&s);
            if let Some(normalized) =
                normalize_ts_tag_and_import_annotations(working, lang == "TSX")
            {
                type_only_imports.extend(
                    ts_qualified_import_types(working)
                        .into_iter()
                        .map(|(start, _)| start)
                        .filter(|&start| {
                            normalized.get(start..start + 6) != Some(b"import".as_slice())
                        }),
                );
                source = Some(normalized);
            }
        }
    } else if language == "CPP" {
        if let Ok(s) = read_source_bytes(path, true) {
            let cli = normalize_cpp_cli(&s);
            let macros = normalize_cpp_export_macros(cli.as_deref().unwrap_or(&s));
            // Block comments inside `#define` spans (Graphify 0.9.122, #5551).
            source = Some(
                crate::extractors::cpp_conditional::normalize_directive_comments(&macros)
                    .unwrap_or(macros),
            );
        }
    } else if language == "PHP" {
        // `(void)` and casts on `match (...)` the grammar cannot parse (#4202).
        if let Ok(s) = read_source_bytes(path, true) {
            source = php_blank_unparsed_casts(&s);
        }
    } else if language == "CSHARP" {
        // Upstream hands the raw bytes to the preprocessor blanking
        // (Graphify 0.9.103) and then to the verbatim-string repair (#3376).
        // Decoded like every other read, so a Windows-1252 file with a
        // directive is not parsed from raw bytes (Graphify 0.9.109, #5194).
        if let Ok(s) = read_source_bytes(path, true) {
            let blanked = blank_csharp_preprocessor(&s[..]);
            source = normalize_csharp_verbatim_interpolation(blanked.as_deref().unwrap_or(&s[..]))
                .or(blanked);
            // Contextual keywords used as names (Graphify 0.9.118, #5043).
            if let Some(escaped) =
                escape_csharp_contextual_names(source.as_deref().unwrap_or(&s[..]))
            {
                source = Some(escaped);
            }
        }
    } else if language == "VUE" {
        let Ok(src) = read_source_text(path, true) else {
            return json!({"nodes":[],"edges":[]});
        };
        let (masked, variant) = js::vue_mask_non_script(&src);
        lang = match variant.as_deref() {
            Some("tsx") => "TSX",
            Some("js" | "jsx") => "JS",
            _ => "TS",
        };
        source = Some(if lang == "JS" {
            masked.into_bytes()
        } else {
            normalize_ts_import_types(masked.as_bytes(), lang == "TSX")
                .unwrap_or_else(|| masked.into_bytes())
        });
        text = Some(src);
    } else if language == "ASTRO" {
        // Only the frontmatter and JS `<script>` bodies are parsed, with the TS
        // grammar (Astro's default); the template is blanked (#2788).
        let Ok(src) = read_source_text(path, true) else {
            return json!({"nodes":[],"edges":[]});
        };
        let masked = astro_mask_non_script(&src);
        lang = "TS";
        source = Some(
            normalize_ts_import_types(masked.as_bytes(), false)
                .unwrap_or_else(|| masked.into_bytes()),
        );
        text = Some(src);
    } else if language == "SVELTE" {
        // Only the `<script>` bodies are parsed; the markup is not JS and made
        // every component a syntax error that hid its symbols (#3928). The
        // grammar follows the first block's `lang`: js/jsx -> JS, else TS.
        let src = match read_source_text(path, true) {
            Ok(src) => src,
            Err(e) => return read_error(e),
        };
        let (masked, variant) = svelte_mask_non_script(&src);
        lang = if matches!(variant.as_deref(), Some("js" | "jsx")) {
            "JS"
        } else {
            "TS"
        };
        source = Some(if lang == "JS" {
            masked.into_bytes()
        } else {
            normalize_ts_import_types(masked.as_bytes(), false)
                .unwrap_or_else(|| masked.into_bytes())
        });
        text = Some(src);
    } else if language == "KOTLIN" {
        // Kotlin 2.2 explicit backing fields (Graphify 0.9.132, #6181).
        if let Ok(s) = read_source_bytes(path, true) {
            let mut padded = s.to_vec();
            if !padded.is_empty() && !padded.ends_with(b"\n") {
                padded.push(b'\n');
            }
            source = normalize_kotlin_explicit_backing_fields(&padded);
        }
    } else if language == "SWIFT" {
        // Modifier-named locals in a `switch` case (Graphify 0.9.124, #5641).
        if let Ok(s) = read_source_bytes(path, true) {
            let mut padded = s.to_vec();
            if !padded.is_empty() && !padded.ends_with(b"\n") {
                padded.push(b'\n');
            }
            source = normalize_swift_switch_modifier_idents(&padded);
        }
    } else if language == "EJS" {
        // An EJS template is HTML with `<% %>` scriptlets and `<script>`
        // blocks; only those JS regions are parsed, with the TS grammar
        // (#3811, #2511).
        let src = match read_source_text(path, true) {
            Ok(src) => src,
            Err(e) => return read_error(e),
        };
        let masked = ejs_mask_non_script(&src);
        lang = "TS";
        source = Some(
            normalize_ts_import_types(masked.as_bytes(), false)
                .unwrap_or_else(|| masked.into_bytes()),
        );
        text = Some(src);
    }
    // Python keeps every call site of a repeated call (Graphify 0.9.130,
    // #5969).
    let mut r = generic_with(path, lang, source.as_deref(), language == "PYTHON");
    match language.as_str() {
        "PYTHON" if r.get("error").is_none() => {
            python_rationale(path, &mut r);
        }
        "JS" if r.get("error").is_none() => {
            js_rationale(path, &mut r);
            rescue_dynamic(path, &mut r, &type_only_imports);
        }
        "CPP" => {
            // Initializers that conditional directives break (Graphify
            // 0.9.106, c848ea2a).
            if let Some(source) = source.as_deref() {
                r = crate::extractors::cpp_conditional::recover(
                    path,
                    source,
                    std::mem::take(&mut r),
                );
            }
            cpp_string_tests(path, &mut r)
        }
        "GROOVY"
            if read_source_text(path, false).is_ok_and(|s| {
                static SPOCK: LazyLock<regex::Regex> =
                    LazyLock::new(|| regex::Regex::new(r#"(?m)^\s*def\s+["']"#).unwrap());
                SPOCK.is_match(&s)
            }) =>
        {
            r = spock_fallback(path, &r);
        }
        "ASTRO" | "SVELTE" | "VUE" | "EJS" => {
            let src = text.unwrap_or_default();
            static DYNAMIC: LazyLock<regex::Regex> =
                LazyLock::new(|| regex::Regex::new(r#"import\(\s*['"]([^'"]+)['"]\s*\)"#).unwrap());
            for c in DYNAMIC.captures_iter(&src) {
                rescued_import(path, &mut r, &c[1], "dynamic_import");
            }
            if language == "EJS" {
                // `<%- include('partial') %>`: the view composition edge.
                static INCLUDE: LazyLock<regex::Regex> = LazyLock::new(|| {
                    regex::Regex::new(r#"<%(?:_|[-=])?\s*include\s*\(\s*['"]([^'"]+)['"]"#).unwrap()
                });
                for c in INCLUDE.captures_iter(&src) {
                    let at = c.get(0).unwrap().start();
                    let line = src[..at].bytes().filter(|b| *b == b'\n').count() + 1;
                    ejs_include(path, &mut r, &c[1], line);
                }
            } else if language != "VUE" {
                static SCRIPT: LazyLock<regex::Regex> = LazyLock::new(|| {
                    regex::Regex::new(r"(?i)<script\b[^>]*>([\s\S]*?)</script\s*>").unwrap()
                });
                static FRONT: LazyLock<regex::Regex> = LazyLock::new(|| {
                    regex::Regex::new(r"\A\s*---\s*\r?\n([\s\S]*?)\r?\n---\s*(?:\r?\n|\z)").unwrap()
                });
                static STATIC_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
                    regex::Regex::new(r#"import\s+(?:[^'"`;]+?\s+from\s+)?['"]([^'"]+)['"]"#)
                        .unwrap()
                });
                let (script, front, static_re) = (&*SCRIPT, &*FRONT, &*STATIC_RE);
                let mut regions = vec![];
                if language == "ASTRO"
                    && let Some(c) = front.captures(&src)
                {
                    regions.push(c[1].to_string());
                }
                regions.extend(script.captures_iter(&src).map(|c| c[1].to_string()));
                for region in regions {
                    for c in static_re.captures_iter(&region) {
                        rescued_import(path, &mut r, &c[1], "imports_from");
                    }
                }
            }
        }
        "PHP" => {
            if let Ok(src) = read_source_text(path, false) {
                let (masked, any) = php_mask_to_script_blocks(&src);
                if any {
                    let extra = generic(path, "JS", Some(masked.as_bytes()));
                    let file = r["nodes"]
                        .get(0)
                        .map(|n| n["id"].clone())
                        .unwrap_or(Value::Null);
                    let mut collide = BTreeSet::new();
                    for n in extra["nodes"].as_array().into_iter().flatten() {
                        if arr(&mut r, "nodes").iter().any(|x| x["id"] == n["id"]) {
                            if n["id"] != file {
                                collide.insert(n["id"].to_string());
                            }
                        } else {
                            arr(&mut r, "nodes").push(n.clone());
                        }
                    }
                    for e in extra["edges"].as_array().into_iter().flatten() {
                        if !collide.contains(&e["source"].to_string())
                            && !collide.contains(&e["target"].to_string())
                        {
                            arr(&mut r, "edges").push(e.clone());
                        }
                    }
                }
            }
        }
        _ => {}
    }
    r
}
/// A request's `bytes` list (development bindings for the byte normalizers).
fn bytes_arg(r: &Value) -> Vec<u8> {
    r["bytes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
        .collect()
}
pub fn dispatch(r: &Value) -> Result<Value> {
    let path = Path::new(r["path"].as_str().unwrap_or(""));
    let source = r["source"].as_str().unwrap_or("");
    Ok(match r["action"].as_str().unwrap_or("extract") {
        "shorten" => json!(shorten_rationale(
            source,
            r["width"].as_u64().unwrap_or(80) as usize
        )),
        "autogenerated" => json!(autogenerated_python(source.as_bytes())),
        "normalize_ts" => json!(
            normalize_ts_import_types(source.as_bytes(), r["tsx"] == true)
                .map(|s| String::from_utf8_lossy(&s).into_owned())
        ),
        "normalize_cpp" => json!(
            normalize_cpp_cli(source.as_bytes()).map(|s| String::from_utf8_lossy(&s).into_owned())
        ),
        "php_mask" => json!(php_mask_to_script_blocks(source)),
        "astro_mask" => json!(astro_mask_non_script(source)),
        "ejs_mask" => json!(ejs_mask_non_script(source)),
        // Byte-level normalizers take the source as a byte list (any bytes).
        "normalize_ts_export_type_star" => {
            json!(normalize_ts_export_type_star(&bytes_arg(r)))
        }
        "normalize_cpp_export_macros" => json!(normalize_cpp_export_macros(&bytes_arg(r))),
        "normalize_cpp_directive_comments" => {
            let b = bytes_arg(r);
            json!(crate::extractors::cpp_conditional::normalize_directive_comments(&b).unwrap_or(b))
        }
        "php_blank_casts" => json!(php_blank_unparsed_casts(&bytes_arg(r))),
        "csharp_verbatim" => json!(normalize_csharp_verbatim_interpolation(&bytes_arg(r))),
        "csharp_broken_escapes" => json!(csharp_broken_escape_offsets(&bytes_arg(r))),
        "rescued_specifier" => json!(rescued_specifier(path, source)),
        // `_read_source_bytes` / `_read_source_text` (warn=False) for the
        // decode comparison in tools/check_extractor_base.py.
        "decode_source" => {
            let bytes = bytes_arg(r);
            let (decoded, guessed) = crate::extractors::base::decode_source(&bytes);
            json!({"bytes": decoded.to_vec(), "guessed": guessed})
        }
        "read_source_text" => match read_source_text(path, false) {
            Ok(text) => json!(text),
            Err(e) => json!({"error": io_compat::read_error(&e, path)}),
        },
        _ => {
            // `extract_python(path, root=...)`: the scan root anchors imports.
            let _root = engine::enter_scan_root(r["scan_root"].as_str().map(Path::new));
            extract_language(path, r["language"].as_str().unwrap_or("PYTHON"))
        }
    })
}
#[cfg(test)]
mod shorten_rationale_tests {
    use super::shorten_rationale;
    /// Expected values come from CPython 3.12 `textwrap.shorten(..., 80, placeholder="…")`
    /// via `graphify.extract._shorten_rationale_label` (httpx docstrings + edge cases).
    #[test]
    fn breaks_on_hyphens_like_textwrap() {
        let cases = [
            (
                "Handlers for Content-Encoding.\n\nSee: https://developer.mozilla.org/en-US/docs/Web/HTTP/Headers/Content-Encoding",
                "Handlers for Content-Encoding. See: https://developer.mozilla.org/en-…",
            ),
            (
                "Guesses the mimetype based on a filename. Defaults to `application/octet-stream`.",
                "Guesses the mimetype based on a filename. Defaults to `application/octet-…",
            ),
            (
                "The Host header should only include the hostname, or hostname:port (for non-default ports).",
                "The Host header should only include the hostname, or hostname:port (for non-…",
            ),
            (
                "Coerce a primitive data type into a string value. Note that we prefer JSON-style 'true'/'false' for boolean values here.",
                "Coerce a primitive data type into a string value. Note that we prefer JSON-…",
            ),
            (
                "All exception classes exposed by HTTPCore are properly mapped to an HTTPX-equivalent exception.",
                "All exception classes exposed by HTTPCore are properly mapped to an HTTPX-…",
            ),
        ];
        for (text, want) in cases {
            assert_eq!(shorten_rationale(text, 80), want, "{text:?}");
        }
    }
    #[test]
    fn fits_and_long_word_and_fallback() {
        assert_eq!(shorten_rationale("  a   b\tc ", 80), "a b c");
        let exact = "x".repeat(80);
        assert_eq!(shorten_rationale(&exact, 80), exact);
        // break_long_words: a single over-long word is cut at width-1 then "…".
        let long = "y".repeat(100);
        assert_eq!(shorten_rationale(&long, 80), format!("{}…", "y".repeat(79)));
        // Long word broken at its last hyphen inside the budget.
        let hy = format!("{}-{}", "a".repeat(50), "b".repeat(50));
        assert_eq!(shorten_rationale(&hy, 80), format!("{}-…", "a".repeat(50)));
        // Em-dash between words is its own chunk and never split.
        assert_eq!(shorten_rationale("alpha--beta", 80), "alpha--beta");
        assert_eq!(shorten_rationale("alpha--beta", 7), "alpha…");
        // Nothing fits at all -> "…" from textwrap -> upstream fallback slice.
        assert_eq!(shorten_rationale("abcdef", 1), "…");
        assert_eq!(shorten_rationale("abcdef", 3), "ab…");
    }
}
