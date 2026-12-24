// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/css.py
// Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/css.py
//! CSS selector extraction for Shopify themes.
//!
//! [`css_selectors`] is a pure scanner (class, id and custom-element type
//! selectors in selector position, with the line of each occurrence);
//! [`extract_css`] turns a theme's `.css` assets into one node per
//! `(file, selector)`. Outside a Shopify theme it returns no nodes, because
//! `.css` is registered for every repository.
//!
//! Offsets are bytes: every blanking keeps the byte length, so the lines of
//! what survives are unchanged.
use crate::{fsutil, ids::make_id, regex_compat::compile};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

/// Pseudo-classes whose argument is itself a selector list: the argument
/// is scanned.
const SELECTOR_PSEUDOS: [&str; 7] = [
    "is",
    "where",
    "not",
    "has",
    "matches",
    "-webkit-any",
    "-moz-any",
];
static BOUNDARY: LazyLock<Regex> = LazyLock::new(|| compile(r"[{};]"));
static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| compile(r"\[[^\]\n]*\]"));
/// `(?<!\\)::?([\w-]+)(\()?`; the look-behind is checked by hand.
static PSEUDO: LazyLock<Regex> = LazyLock::new(|| compile(r"::?([\w-]+)(\()?"));
/// `.x` / `#x` anywhere; a type selector only when it is a hyphenated
/// custom element name. Upstream's look-arounds (`(?<!\\)` before `.`/`#`,
/// `(?<![\w.#\\-])` before and `(?![\w-])` after a type) are checked by
/// [`token_ok`].
/// Anchored: [`tokens`] tries it at each offset where a match could pass.
static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    compile(r"^(?:[.#](?:[A-Za-z_-]|\\.)(?:[\w-]|\\.)*|[A-Za-z][A-Za-z0-9]*(?:-[A-Za-z0-9]+)+)")
});
static ESCAPE: LazyLock<Regex> = LazyLock::new(|| compile(r"\\(.)"));

/// Every byte but newlines replaced with a space.
pub(crate) fn blank(chunk: &str) -> String {
    chunk
        .bytes()
        .map(|b| if b == b'\n' { '\n' } else { ' ' })
        .collect()
}

/// `_mask_noise`: blank comments and string literals, keeping newlines. An
/// unterminated one runs to the end.
fn mask_noise(text: &str) -> String {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut pos = 0;
    loop {
        let found = (pos..n).find(|&i| {
            bytes[i] == b'"'
                || bytes[i] == b'\''
                || (bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*'))
        });
        let Some(start) = found else {
            out.push_str(&text[pos..]);
            break;
        };
        let end = if bytes[start] == b'/' {
            text[start + 2..]
                .find("*/")
                .map_or(n, |c| start + 2 + c + 2)
        } else {
            let opener = bytes[start];
            let mut end = start + 1;
            while end < n && bytes[end] != opener && bytes[end] != b'\n' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            let mut end = end.min(n);
            if end < n && bytes[end] == opener {
                end += 1;
            }
            end
        };
        // An escape before a multi-byte character may stop inside it; the
        // blanked span then ends at the next character boundary.
        let end = (end..=n).find(|&e| text.is_char_boundary(e)).unwrap_or(n);
        out.push_str(&text[pos..start]);
        out.push_str(&blank(&text[start..end]));
        pos = end;
    }
    out
}

/// `_blank_pseudos`: blank attribute selectors and pseudo-classes; keep the
/// arguments of `:is/:not/:where/:has`.
fn blank_pseudos(prelude: &str) -> String {
    let work = ATTRIBUTE.replace_all(prelude, |c: &regex::Captures<'_>| " ".repeat(c[0].len()));
    let work = work.into_owned();
    let mut view = work.clone().into_bytes();
    let bytes = work.as_bytes();
    let mut pos = 0;
    while pos <= work.len() {
        super::base::checkpoint();
        let Some(m) = PSEUDO.captures_at(&work, pos) else {
            break;
        };
        let whole = m.get(0).unwrap();
        if whole.start() > 0 && bytes[whole.start() - 1] == b'\\' {
            pos = whole.start() + 1;
            continue;
        }
        let mut end = whole.end();
        if m.get(2).is_some() && !SELECTOR_PSEUDOS.contains(&m[1].to_lowercase().as_str()) {
            let mut depth = 1i64;
            while end < bytes.len() && depth != 0 {
                depth += i64::from(bytes[end] == b'(') - i64::from(bytes[end] == b')');
                end += 1;
            }
        }
        for b in &mut view[whole.start()..end] {
            if *b != b'\n' {
                *b = b' ';
            }
        }
        pos = end;
    }
    // Only whole characters were blanked (the spans start and end at ASCII
    // bytes or at the end), so the bytes stay UTF-8.
    String::from_utf8(view).unwrap_or_default()
}

/// Python's `\w` for one character.
pub(crate) fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Upstream's look-arounds around a [`TOKEN`] match at `start..end`.
fn token_ok(view: &str, start: usize, end: usize) -> bool {
    let before = view[..start].chars().next_back();
    if matches!(view.as_bytes()[start], b'.' | b'#') {
        return before != Some('\\');
    }
    let after = view[end..].chars().next();
    !before.is_some_and(|c| is_word(c) || matches!(c, '.' | '#' | '\\' | '-'))
        && !after.is_some_and(|c| is_word(c) || c == '-')
}

/// The [`TOKEN`] matches of `view` that pass [`token_ok`], as `(offset,
/// text)`; a match that does not is retried one character later, as the
/// upstream search does. Only offsets where a match could pass the check
/// before it are tried (a `.`/`#` not after `\`, a letter after none of
/// `\w.#\-`): searching again from the next character re-read the rest of a
/// long rejected match each time, quadratic in its length.
fn tokens(view: &str) -> Vec<(usize, &str)> {
    let mut out = vec![];
    let mut pos = 0;
    let mut before: Option<char> = None;
    for (i, c) in view.char_indices() {
        let previous = before;
        before = Some(c);
        if i < pos {
            continue;
        }
        let candidate = match c {
            '.' | '#' => previous != Some('\\'),
            c if c.is_ascii_alphabetic() => {
                !previous.is_some_and(|p| is_word(p) || matches!(p, '.' | '#' | '\\' | '-'))
            }
            _ => false,
        };
        if !candidate {
            continue;
        }
        super::base::in_time();
        let Some(m) = TOKEN.find(&view[i..]) else {
            continue;
        };
        let (start, end) = (i, i + m.end());
        if token_ok(view, start, end) {
            out.push((start, &view[start..end]));
            pos = end.max(start + 1);
        }
    }
    out
}

/// Every class, id and custom-element selector in selector position, as
/// `(selector, line)`. Comments, strings, declaration values, at-rule
/// preludes and pseudo-classes yield nothing. A selector that appears
/// several times is returned once per appearance.
pub fn css_selectors(text: &str) -> Vec<(String, usize)> {
    let clean = mask_noise(text);
    let newlines: Vec<usize> = clean.match_indices('\n').map(|(i, _)| i).collect();
    let mut found = vec![];
    let mut start = 0;
    for m in BOUNDARY.find_iter(&clean) {
        if m.as_str() != "{" {
            start = m.end();
            continue;
        }
        let prelude = &clean[start..m.start()];
        if !prelude.trim_start().starts_with('@') {
            let view = blank_pseudos(prelude);
            for tm in tokens(&view) {
                let at = start + tm.0;
                let line = newlines.partition_point(|&n| n < at) + 1;
                found.push((ESCAPE.replace_all(tm.1, "$1").into_owned(), line));
            }
        }
        start = m.end();
    }
    found
}

/// Stable node id of `selector` in the file keyed by `rel_path` (the string
/// used for its file node). The hash tells apart selectors that `make_id`
/// would fold together (`.a-b` / `.a_b`, `.x` / `#x`).
pub fn css_selector_id(rel_path: &str, selector: &str) -> String {
    use sha1::{Digest, Sha1};
    let digest = Sha1::digest(selector.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    make_id(["css_selector", rel_path, selector, &hex[..8]])
}

/// One node per selector (first appearance) and one `contains` edge per
/// appearance from `file_id`.
pub fn selector_nodes_edges(
    path: &Path,
    file_id: &str,
    selectors: &[(String, usize)],
    line_offset: usize,
) -> (Vec<Value>, Vec<Value>) {
    let str_path = fsutil::path_string(path);
    let mut nodes = vec![];
    let mut edges = vec![];
    let mut seen = HashSet::new();
    for (selector, line) in selectors {
        let nid = css_selector_id(&str_path, selector);
        let absolute = line + line_offset;
        if seen.insert(nid.clone()) {
            nodes.push(json!({
                "id": nid, "label": selector, "file_type": "code",
                "source_file": str_path, "source_location": format!("L{absolute}"),
            }));
        }
        edges.push(json!({
            "source": file_id, "target": nid, "relation": "contains", "confidence": "EXTRACTED",
            "source_file": str_path, "source_location": format!("L{absolute}"), "weight": 1.0,
        }));
    }
    (nodes, edges)
}

/// Extraction result for CSS `text` that lives in `path`: the file node plus
/// its selectors.
pub fn css_result(path: &Path, text: &str) -> Value {
    let str_path = fsutil::path_string(path);
    let file_id = make_id([str_path.as_str()]);
    let (nodes, edges) = selector_nodes_edges(path, &file_id, &css_selectors(text), 0);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut all = vec![json!({
        "id": file_id, "label": name, "file_type": "code",
        "source_file": str_path, "source_location": null,
    })];
    all.extend(nodes);
    json!({"nodes": all, "edges": edges})
}

/// Selector nodes of a `.css` file inside a Shopify theme; an empty
/// `skipped` result elsewhere.
pub fn extract_css(path: &Path) -> Value {
    let Ok(text) = super::base::read_source_text(path, true) else {
        return json!({"error": format!("cannot read {}", fsutil::path_string(path))});
    };
    let path = crate::detect_ignore::absolute_lexical(path);
    if super::liquid::find_theme_root(&path).is_none() {
        return json!({"nodes": [], "edges": [], "skipped": "not a shopify theme"});
    }
    css_result(&path, &text)
}
