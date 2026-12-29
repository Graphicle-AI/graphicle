// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/sql.py
//! Native translation of graphify/extractors/sql.py, including recovery semantics.
use super::base::{file_stem, make_id};
use crate::{Result, fsutil, io_compat, unicode15::WORD_RANGES};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::LazyLock,
};
use tree_sitter::Node;

fn trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}
/// Unqualified definitions live in the first `search_path` schema (PR #3020).
const DEFAULT_SCHEMA: &str = "public";
/// `_clean_part`: one name part without T-SQL brackets. The parser hands over
/// `dbo].[Orders` for `[dbo].[Orders]`, so a part may keep only one of its two
/// brackets; `]]` inside a bracketed name is an escaped `]` (0.9.94, #4635).
fn clean_part(part: &str) -> String {
    let part = part.strip_prefix('[').unwrap_or(part);
    part.strip_suffix(']').unwrap_or(part).replace("]]", "]")
}
/// `_clean_ident`: the display form of an object name, T-SQL brackets removed
/// and the schema kept (`[dbo].[Orders]` and `dbo].[Orders` both give
/// `dbo.Orders`). Double-quoted parts keep their quotes. Labels only: node ids
/// come from the text as written.
pub fn clean_ident(name: &str) -> String {
    // `tbl@link` (an Oracle database link) keeps its link (Graphify 0.9.108,
    // #5169).
    if let Some((table, link)) = name.split_once('@') {
        return format!("{}@{link}", clean_ident(table));
    }
    if !name.contains(['[', ']']) {
        return name.to_owned();
    }
    name.split('.')
        .map(trim)
        .map(|part| {
            if part.starts_with('"') {
                part.to_owned()
            } else {
                clean_part(part)
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}
/// `_norm_ident`: the key of a name for reference resolution. One pair of
/// double quotes or backticks is stripped from each part, T-SQL brackets are
/// cleaned, and the result is lowercased: `"public"."users"`, `public.users`
/// and `PUBLIC.USERS` all give `public.users`, and `[dbo].[Orders]`, the
/// parser's `dbo].[Orders` and `dbo.Orders` give `dbo.orders`.
pub fn norm_ident(name: &str) -> String {
    if let Some((table, link)) = name.split_once('@') {
        return format!("{}@{}", norm_ident(table), norm_ident(link));
    }
    name.split('.')
        .map(|part| {
            let p = trim(part);
            let p = if p.len() >= 2
                && ((p.starts_with('"') && p.ends_with('"'))
                    || (p.starts_with('`') && p.ends_with('`')))
            {
                p[1..p.len() - 1].to_owned()
            } else {
                clean_part(p)
            };
            p.to_lowercase()
        })
        .collect::<Vec<_>>()
        .join(".")
}
fn pair(chars: &[char], start: usize, a: char, b: char) -> bool {
    chars.get(start) == Some(&a) && chars.get(start + 1) == Some(&b)
}
fn blank(chars: &[char], out: &mut String, start: usize, end: usize) {
    out.extend(
        chars[start..end]
            .iter()
            .map(|c| if *c == '\n' { '\n' } else { ' ' }),
    );
}
fn blank_tail_and_carry(chars: &[char], out: &mut String, mut k: usize) -> usize {
    loop {
        let eol = chars[k..]
            .iter()
            .position(|c| *c == '\n')
            .map_or(chars.len(), |p| k + p);
        let mut depth = 0usize;
        let mut m = k;
        while m < eol {
            if pair(chars, m, '/', '*') {
                depth += 1;
                m += 2;
            } else if pair(chars, m, '*', '/') {
                depth = depth.saturating_sub(1);
                m += 2;
            } else {
                m += 1;
            }
        }
        blank(chars, out, k, eol);
        k = eol;
        if depth == 0 {
            return k;
        }
        let mut j = k;
        while j < chars.len() && depth > 0 {
            if pair(chars, j, '/', '*') {
                depth += 1;
                j += 2;
            } else if pair(chars, j, '*', '/') {
                depth -= 1;
                j += 2;
            } else {
                j += 1;
            }
        }
        blank(chars, out, k, j);
        k = j;
        if k >= chars.len() {
            return k;
        }
    }
}
/// Offsets are Unicode character offsets, matching Python rather than UTF-8 bytes.
pub fn scan_sql(text: &str) -> (String, Vec<(usize, usize)>) {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(text.len());
    let mut spans = vec![];
    let mut i = 0;
    while i < n {
        match chars[i] {
            '\'' => {
                let mut j = i + 1;
                while j < n && chars[j] != '\n' {
                    if chars[j] == '\'' {
                        if chars.get(j + 1) == Some(&'\'') {
                            j += 2;
                            continue;
                        }
                        j += 1;
                        break;
                    }
                    j += 1;
                }
                blank(&chars, &mut out, i, j);
                i = j;
            }
            '"' | '[' => {
                let closer = if chars[i] == '"' { '"' } else { ']' };
                let mut j = i + 1;
                let mut closed = false;
                while j < n && chars[j] != '\n' {
                    if chars[j] == closer {
                        if chars.get(j + 1) == Some(&closer) {
                            j += 2;
                            continue;
                        }
                        j += 1;
                        closed = true;
                        break;
                    }
                    j += 1;
                }
                let span: String = chars[i..j].iter().collect();
                if closed && !span.contains("--") && !span.contains("/*") {
                    spans.push((i, j));
                    out.push_str(&span);
                    i = j;
                } else {
                    i = blank_tail_and_carry(&chars, &mut out, i);
                }
            }
            '-' if pair(&chars, i, '-', '-') => {
                let j = chars[i..]
                    .iter()
                    .position(|c| *c == '\n')
                    .map_or(n, |p| i + p);
                blank(&chars, &mut out, i, j);
                i = j;
            }
            '/' if pair(&chars, i, '/', '*') => {
                let mut depth = 1usize;
                let mut j = i + 2;
                while j < n && depth > 0 {
                    if pair(&chars, j, '/', '*') {
                        depth += 1;
                        j += 2;
                    } else if pair(&chars, j, '*', '/') {
                        depth -= 1;
                        j += 2;
                    } else {
                        j += 1;
                    }
                }
                blank(&chars, &mut out, i, j);
                i = j;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    (out, spans)
}
fn compile(pattern: &str) -> Regex {
    compile_flags("", pattern)
}
/// [`compile`] with inline `flags` (`(?m)`) put ahead of the case-folded
/// pattern. Letters inside a character class are left alone: a class spells
/// out the cases it matches (`[A-Za-zİıſK_]`).
fn compile_flags(flags: &str, pattern: &str) -> Regex {
    let mut folded = String::from(flags);
    let mut chars = pattern.chars();
    let mut in_class = false;
    while let Some(c) = chars.next() {
        if c == '\\' {
            folded.push(c);
            if let Some(n) = chars.next() {
                folded.push(n);
            }
        } else if c == '[' && !in_class {
            in_class = true;
            folded.push(c);
        } else if c == ']' && in_class {
            in_class = false;
            folded.push(c);
        } else if c.is_ascii_alphabetic() && !in_class {
            folded.push('[');
            folded.push(c.to_ascii_lowercase());
            folded.push(c.to_ascii_uppercase());
            match c.to_ascii_lowercase() {
                'i' => folded.push_str("İı"),
                's' => folded.push('ſ'),
                'k' => folded.push('K'),
                _ => (),
            }
            folded.push(']');
        } else {
            folded.push(c);
        }
    }
    let word = format!(
        "[{}]",
        WORD_RANGES
            .iter()
            .map(|(a, b)| format!(r"\u{{{a:x}}}-\u{{{b:x}}}"))
            .collect::<String>()
    );
    let boundary = r"\b";
    let space = fsutil::PY_WHITESPACE
        .trim_start_matches('[')
        .trim_end_matches(']');
    Regex::new(
        &folded
            .replace(r"\b", boundary)
            .replace(r"\w", &word)
            .replace(r"\S", &format!("[^{space}]"))
            .replace(r"\s", fsutil::PY_WHITESPACE),
    )
    .expect("verified static SQL expression")
}
/// `_TRIGGER_IDENT`: one name, delimited or bare, schema-qualified or not.
const IDENT: &str = concat!(
    r#"(?:"(?:[^"\n]|"")+"|\[(?:[^\]\n]|\]\])+\]|[\w$]+)"#,
    r#"(?:\s*\.\s*(?:"(?:[^"\n]|"")+"|\[(?:[^\]\n]|\]\])+\]|[\w$]+))*"#
);
/// Check that the text immediately following a body table identifier does not
/// continue with identifier/`$`/`@` characters or a dot (`tempdb..#x`, `dbo.fn(`, `tbl@link`).
fn is_body_tail_ok(after: &str) -> bool {
    if let Some(ch) = after.chars().next()
        && (ch.is_alphanumeric() || matches!(ch, '_' | '$' | '@'))
    {
        return false;
    }
    !after.trim_start_matches(python_space).starts_with('.')
}

fn is_plsql_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '$' | '#')
}

fn plsql_block_boundaries_ok(text: &str, start: usize, end: usize) -> bool {
    let before_ok = text[..start]
        .chars()
        .next_back()
        .is_none_or(|ch| !is_plsql_word_char(ch) && !matches!(ch, '.' | ':' | '"'));
    let after_ok = text[end..]
        .chars()
        .next()
        .is_none_or(|ch| !is_plsql_word_char(ch) && ch != '"');
    before_ok && after_ok
}

fn plsql_head_end_boundaries_ok(text: &str, start: usize, end: usize) -> bool {
    if &text[start..end] == ";" {
        return true;
    }
    let before_ok = text[..start]
        .chars()
        .next_back()
        .is_none_or(|ch| !is_plsql_word_char(ch) && ch != '.');
    let after_ok = text[end..]
        .chars()
        .next()
        .is_none_or(|ch| !is_plsql_word_char(ch));
    before_ok && after_ok
}

fn find_plsql_head_end(text: &str, start: usize) -> Option<(usize, usize)> {
    let mut pos = start;
    while let Some(m) = P.plsql_head_end.find_at(text, pos) {
        if plsql_head_end_boundaries_ok(text, m.start(), m.end()) {
            return Some((m.start(), m.end()));
        }
        pos = m.end().max(pos + 1);
    }
    None
}

fn find_body_end(text: &str, start: usize) -> Option<usize> {
    static TEMP_TABLE: LazyLock<Regex> = LazyLock::new(|| compile(r"^\s+TABLE\s+[#@]"));
    let mut pos = start;
    while let Some(m) = P.body_end.find_at(text, pos) {
        if TEMP_TABLE.is_match(&text[m.end()..]) {
            pos = m.end().max(pos + 1);
            continue;
        }
        return Some(m.start());
    }
    None
}

fn resolve_package_match<'a>(c: &regex::Captures<'a>) -> (bool, &'a str, usize) {
    if let Some(body) = c.get(1)
        && matches!(c[2].to_ascii_uppercase().as_str(), "IS" | "AS")
    {
        return (false, body.as_str(), body.end());
    }
    (
        c.get(1).is_some(),
        c.get(2).unwrap().as_str(),
        c.get(0).unwrap().end(),
    )
}

struct MaskIndex {
    line_starts: Vec<usize>,
    is_ascii: bool,
    checkpoints: Vec<(usize, usize)>,
}

impl MaskIndex {
    fn new(text: &str) -> Self {
        let mut line_starts = vec![0usize];
        let mut is_ascii = true;
        for (idx, b) in text.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(idx + 1);
            }
            if b >= 0x80 {
                is_ascii = false;
            }
        }
        let mut checkpoints = Vec::new();
        if !is_ascii {
            for (chars, (byte, _)) in text.char_indices().enumerate() {
                if chars & 0xff == 0 {
                    checkpoints.push((byte, chars));
                }
            }
        }
        Self {
            line_starts,
            is_ascii,
            checkpoints,
        }
    }

    fn line_of(&self, byte_pos: usize) -> usize {
        self.line_starts.partition_point(|&s| s <= byte_pos)
    }

    fn char_at(&self, text: &str, byte_pos: usize) -> usize {
        if self.is_ascii {
            return byte_pos;
        }
        let idx = self.checkpoints.partition_point(|&(b, _)| b <= byte_pos);
        if idx == 0 {
            text[..byte_pos].chars().count()
        } else {
            let (base_b, base_c) = self.checkpoints[idx - 1];
            base_c + text[base_b..byte_pos].chars().count()
        }
    }
}

fn in_masked_span(char_pos: usize, spans: &[(usize, usize)]) -> bool {
    let idx = spans.partition_point(|&(s, _)| s <= char_pos);
    idx > 0 && char_pos < spans[idx - 1].1
}
/// `_BODY_TABLE_IDENT`: a table name with an optional `@dblink` suffix
/// (Graphify 0.9.108, #5169).
const BODY_TABLE_IDENT: &str = concat!(
    r#"(?:"(?:[^"\n]|"")+"|\[(?:[^\]\n]|\]\])+\]|[\w$]+)"#,
    r#"(?:\s*\.\s*(?:"(?:[^"\n]|"")+"|\[(?:[^\]\n]|\]\])+\]|[\w$]+))*"#,
    r#"(?:@(?:"(?:[^"\n]|"")+"|\[(?:[^\]\n]|\]\])+\]|[\w$.]+))?"#
);
/// `_BODY_NON_TABLES`: words after FROM/JOIN/INTO/UPDATE/... that name no
/// table, and words that are no alias.
const BODY_NON_TABLES: &[&str] = &[
    "select",
    "where",
    "set",
    "dual",
    "null",
    "true",
    "false",
    "first",
    "skip",
    "rows",
    "next",
    "only",
    "lateral",
    "values",
    "when",
    "then",
    "output",
    "default",
    "cascade",
    "with",
    "top",
    "statistics",
    "into",
    "as",
    "on",
    "using",
    "not",
    "exists",
    "inserted",
    "deleted",
    "openquery",
    "openrowset",
    "opendatasource",
    "inner",
    "left",
    "right",
    "full",
    "cross",
    "outer",
    "join",
    "group",
    "order",
    "having",
    "union",
    "except",
    "intersect",
    "option",
    "for",
    "from",
    "pivot",
    "unpivot",
    "tablesample",
    "natural",
    "apply",
];
struct Patterns {
    routines: Regex,
    triggers: Regex,
    references: Regex,
    fb: Regex,
    for_table: Regex,
    cte: Regex,
    reads: Regex,
    update: Regex,
    table: Regex,
    end: Regex,
    table_recovery: Regex,
    body_end: Regex,
    body_read: Regex,
    body_write: Regex,
    body_comma_table: Regex,
    body_alias: Regex,
    body_event: Regex,
    body_from_not_table: Regex,
    go_line: Regex,
    package: Regex,
    plsql_block: Regex,
    plsql_head_end: Regex,
    plsql_call_spec: Regex,
}
static P: LazyLock<Patterns> = LazyLock::new(|| Patterns {
    // Oracle's default DDL export writes `CREATE OR REPLACE [NON]EDITIONABLE
    // PROCEDURE|FUNCTION|TRIGGER` (Graphify 0.9.108, #5167).
    routines: compile(concat!(
        r"\bCREATE\s+(?:OR\s+(?:REPLACE|ALTER)\s+)?(?:(?:NON)?EDITIONABLE\s+)?",
        r"(?:FUNCTION|PROC(?:EDURE)?)\s+",
        r"(?:IF\s+NOT\s+EXISTS\s+)?",
        r#"((?:"(?:[^"\n]|"")+"|\[(?:[^\]\n]|\]\])+\]|[\w$]+)"#,
        r#"(?:\s*\.\s*(?:"(?:[^"\n]|"")+"|\[(?:[^\]\n]|\]\])+\]|[\w$]+))*)"#
    )),
    // `_TRIGGER_RECOVERY_RX` (0.9.71): a trigger with a procedural body lands
    // in an ERROR node; the subject table is the first ON after the name.
    // `(?:.|\n)` is Python's DOTALL `.`.
    triggers: compile(concat!(
        r"\bCREATE\s+(?:OR\s+(?:REPLACE|ALTER)\s+)?(?:(?:NON)?EDITIONABLE\s+)?TRIGGER\s+",
        r"(?:IF\s+NOT\s+EXISTS\s+)?",
        r#"((?:"(?:[^"\n]|"")+"|\[(?:[^\]\n]|\]\])+\]|[\w$]+)"#,
        r#"(?:\s*\.\s*(?:"(?:[^"\n]|"")+"|\[(?:[^\]\n]|\]\])+\]|[\w$]+))*)"#,
        r"(?:.|\n)*?\bON\s+",
        r#"((?:"(?:[^"\n]|"")+"|\[(?:[^\]\n]|\]\])+\]|[\w$]+)"#,
        r#"(?:\s*\.\s*(?:"(?:[^"\n]|"")+"|\[(?:[^\]\n]|\]\])+\]|[\w$]+))*)"#
    )),
    references: compile(r"\bREFERENCES\s+([\w$]+)"),
    fb: compile(r"^CREATE\s+(?:OR\s+(?:REPLACE|ALTER)\s+)?(PROCEDURE|TRIGGER|FUNCTION)\s+([\w$]+)"),
    for_table: compile(r"\bFOR\s+([\w$]+)"),
    cte: compile(r"(?:\bWITH\s+(?:RECURSIVE\s+)?|,\s*)([\w$]+)\s*(?:\([^()]*\))?\s+AS\s*\("),
    reads: compile(r"\b(?:FROM|JOIN|INTO)\s+([\w$]+)"),
    update: compile(r"\bUPDATE\s+([\w$]+)"),
    table: compile(r"CREATE\s+TABLE\s+([\w$]+)\s*\("),
    end: compile(r"(?:^|\n)(?:CREATE|SET\s+TERM|ALTER)\s"),
    // `_TABLE_RECOVERY_RX` (0.9.95, #4613): a CREATE TABLE the grammar put in
    // an ERROR node (MySQL `DEFAULT current_timestamp()`).
    table_recovery: compile(&format!(
        r"\bCREATE\s+(?:OR\s+(?:REPLACE|ALTER)\s+)?TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?({IDENT})"
    )),
    // `_BODY_END_RX` (0.9.94, #4635): a routine body runs to the next
    // CREATE/ALTER at a line start (not `CREATE TABLE #tmp`/`@tbl`), a `GO [n]`
    // line, or the end.
    body_end: compile_flags(
        "(?m)",
        r"^[ \t]*(?:GO(?:[ \t]+\d+)?[ \t\r]*;?[ \t\r]*$|(?:CREATE|ALTER)\b)",
    ),
    body_read: compile(&format!(r"\b(?:FROM|JOIN)\s+({BODY_TABLE_IDENT})")),
    body_write: compile(&format!(
        r"\b(INSERT(?:\s+INTO)?|UPDATE(?:\s+TOP\s*\([^)]*\))?|DELETE(?:\s+TOP\s*\([^)]*\))?(?:\s+FROM)?|MERGE(?:\s+INTO)?|INTO)\s+({BODY_TABLE_IDENT})"
    )),
    // `_BODY_COMMA_TABLE_RX.match(masked, pos)`: the next table of a comma
    // join (`FROM a, b`), anchored (Graphify 0.9.108, #5169).
    body_comma_table: compile(&format!(r"^\s*,\s*({BODY_TABLE_IDENT})")),
    // `_BODY_ALIAS_RX.match(masked, end)`, anchored at the text it is given.
    body_alias: compile("^\\s+(?:AS\\s+)?([A-Za-z\u{130}\u{131}\u{17f}\u{212a}_][\\w$]*)"),
    body_event: compile(r"(?:\b(?:ON|FOR|AFTER|BEFORE|OF)|,)\s*$"),
    body_from_not_table: compile(concat!(
        r"(?:\b(?:EXTRACT|TRIM|SUBSTRING|OVERLAY|POSITION)\s*\([^()]*|\bDISTINCT\s+",
        r"|\bFETCH\s+(?:NEXT|PRIOR|FIRST|LAST|(?:ABSOLUTE|RELATIVE)\s+\S+)\s+)$"
    )),
    // `_GO_LINE_RX` (0.9.94, #4651): a `GO [n]` batch separator alone on its line.
    go_line: compile_flags("(?m)", r"^[ \t]*(GO(?:[ \t]+\d+)?)[ \t\r]*;?[ \t\r]*$"),
    // `_PACKAGE_RECOVERY_RX` (Graphify 0.9.110, #5168): `CREATE PACKAGE body
    // IS` names a package called body.
    package: compile(&format!(
        r"\bCREATE\s+(?:OR\s+REPLACE\s+)?(?:(?:NON)?EDITIONABLE\s+)?PACKAGE\s+(?:(BODY)\s+)?(?:IF\s+NOT\s+EXISTS\s+)?({IDENT})"
    )),
    // `_PLSQL_BLOCK_RX`: subprogram heads, block openers and ENDs. `END IF` /
    // `END LOOP` close openers that are not tracked; `END CASE` is consumed
    // whole. Lookaround boundaries checked in `plsql_block_boundaries_ok`.
    plsql_block: compile(concat!(
        r#"(?:(?:PROCEDURE|FUNCTION)\s+("(?:[^"\n]|"")+"|[\w$#]+)"#,
        r#"|(BEGIN|CASE)|END(?:\s+(IF|LOOP)|\s+CASE)?)"#
    )),
    plsql_head_end: compile(r"(?:;|(?:IS|AS))"),
    // `PROCEDURE p AS LANGUAGE JAVA NAME ...;` is a definition with no block.
    plsql_call_spec: compile(r"^\s*(?:LANGUAGE|EXTERNAL)\b"),
});
/// `_package_members` (Graphify 0.9.110, #5168): `(name, offset, body span,
/// is_definition)` for each subprogram declared at package level between
/// `start` (the end of the package name) and `limit`. A member whose END is
/// not found gets no span.
type PackageMember = (String, usize, Option<(usize, usize)>, bool);
fn package_members(masked: &str, start: usize, limit: usize) -> Result<Vec<PackageMember>> {
    let text = &masked[..limit];
    let Some((pkg_head_start, pkg_head_end)) = find_plsql_head_end(text, start) else {
        return Ok(vec![]);
    };
    if &text[pkg_head_start..pkg_head_end] == ";" {
        return Ok(vec![]);
    }
    let mut members: Vec<PackageMember> = vec![];
    // Per open block: true while in a declarative part.
    let mut stack: Vec<bool> = vec![];
    let mut open_member: Option<(usize, usize)> = None;
    let mut in_init = false;
    let mut pos = pkg_head_end;
    while let Some(tok) = P.plsql_block.captures_at(text, pos) {
        let whole = tok.get(0).unwrap();
        // `END if_valid;` is a plain END and a name beginning with IF, LOOP
        // or CASE, not `END IF`.
        let plain_end = tok.get(1).is_none() && tok.get(2).is_none();
        let (whole_end, suffix) =
            if plain_end && !plsql_block_boundaries_ok(text, whole.start(), whole.end()) {
                (whole.start() + "END".len(), None)
            } else {
                (whole.end(), tok.get(3))
            };
        if !plsql_block_boundaries_ok(text, whole.start(), whole_end) {
            pos = whole.start()
                + text[whole.start()..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
            continue;
        }
        pos = whole_end.max(whole.start() + 1);
        if let Some(name) = tok.get(1).filter(|g| !g.as_str().is_empty()) {
            if stack.last() == Some(&false) {
                continue;
            }
            let head = find_plsql_head_end(text, whole.end());
            let is_def = head.is_some_and(|(s, e)| &text[s..e] != ";");
            if stack.is_empty() {
                members.push((name.as_str().to_string(), whole.start(), None, is_def));
            }
            if let Some((_, head_end)) = head.filter(|_| is_def)
                && !P.plsql_call_spec.is_match(&text[head_end..])
            {
                if stack.is_empty() {
                    open_member = Some((members.len() - 1, head_end));
                }
                stack.push(true);
            }
        } else if let Some(word) = tok.get(2).filter(|g| !g.as_str().is_empty()) {
            let begin = word.as_str().eq_ignore_ascii_case("begin");
            if begin && stack.last() == Some(&true) {
                *stack.last_mut().unwrap() = false;
            } else {
                in_init = in_init || (stack.is_empty() && begin);
                stack.push(false);
            }
        } else if suffix.is_none_or(|g| g.as_str().is_empty()) {
            if stack.is_empty() {
                break;
            }
            stack.pop();
            if stack.is_empty() && in_init {
                break;
            }
            if stack.is_empty()
                && let Some((index, body_start)) = open_member.take()
            {
                members[index].2 = Some((body_start, whole.start()));
            }
        }
    }
    Ok(members)
}
/// `_is_temp`: `#t` / `##t` / `@t`, a temp table or a table variable:
/// session state, not a schema object (Graphify 0.9.110, #5146).
fn is_temp(table: &str) -> bool {
    let t = table.trim_start_matches('[');
    t.starts_with('#') || t.starts_with('@')
}
/// Python's `str.isspace`.
fn python_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}
/// `text[max(0, end - count):end]` in characters, `end` a byte offset.
fn chars_before(text: &str, end: usize, count: usize) -> &str {
    let start = text[..end]
        .char_indices()
        .rev()
        .nth(count.saturating_sub(1))
        .map_or(0, |(i, _)| i);
    if count == 0 {
        &text[end..end]
    } else {
        &text[start..end]
    }
}
/// `_routine_body_refs`: `(relation, table name as written, byte offset)` for
/// each table a masked routine body reads (`FROM`/`JOIN`) or writes
/// (`INSERT`/`UPDATE`/`DELETE`/`MERGE`/`SELECT ... INTO`), in source order.
/// Temp tables and variables never match the identifier atom; CTE names and
/// keywords are dropped; the target of `UPDATE o ... FROM dbo.Orders o` is
/// resolved through the alias (0.9.94, #4635).
///
/// With `plsql` a bare `INTO` is not a write: PL/SQL's `SELECT`/`FETCH`/
/// `RETURNING ... INTO` name a variable (Graphify 0.9.110, #5168).
fn routine_body_refs(masked: &str, plsql: bool) -> Result<Vec<(&'static str, String, usize)>> {
    let mut non_tables: HashSet<String> = BODY_NON_TABLES.iter().map(|s| s.to_string()).collect();
    for c in captures(&P.cte, masked)? {
        non_tables.insert(norm_ident(&c[1]));
    }
    let usable = |name: &str| !non_tables.contains(&norm_ident(name));
    let mut writes: Vec<(usize, usize, String)> = vec![];
    for m in captures(&P.body_write, masked)? {
        let whole = m.get(0).unwrap();
        if !is_body_tail_ok(&masked[whole.end()..]) {
            continue;
        }
        if plsql && m[1].to_uppercase() == "INTO" {
            continue;
        }
        if m[1].to_uppercase() != "INTO"
            && P.body_event
                .is_match(chars_before(masked, whole.start(), 30))
        {
            continue;
        }
        if usable(&m[2]) {
            writes.push((whole.start(), whole.end(), m[2].to_owned()));
        }
    }
    let mut reads: Vec<(usize, String)> = vec![];
    let mut aliases: HashMap<String, String> = HashMap::new();
    for m in captures(&P.body_read, masked)? {
        let whole = m.get(0).unwrap();
        if !is_body_tail_ok(&masked[whole.end()..]) {
            continue;
        }
        if writes
            .iter()
            .any(|(s, e, _)| *s <= whole.start() && whole.start() < *e)
        {
            continue;
        }
        if P.body_from_not_table
            .is_match(chars_before(masked, whole.start(), 200))
        {
            continue;
        }
        // `FROM dbo.fn_split(@x)` calls a table-valued function: not a table.
        if !usable(&m[1])
            || masked[whole.end()..]
                .trim_start_matches(python_space)
                .starts_with('(')
        {
            continue;
        }
        reads.push((whole.start(), m[1].to_owned()));
        let mut pos = whole.end();
        if let Some(alias) = P.body_alias.captures(&masked[pos..]) {
            let end = alias.get(0).unwrap().end();
            let alias = alias[1].to_lowercase();
            if !non_tables.contains(&alias) {
                aliases.entry(alias).or_insert_with(|| m[1].to_owned());
                pos += end;
            }
        }
        // `FROM a, b`: every table of a comma join is read (Graphify
        // 0.9.108, #5169).
        if whole
            .as_str()
            .trim_start()
            .get(..4)
            .is_some_and(|w| w.eq_ignore_ascii_case("from"))
        {
            while let Some(c) = P.body_comma_table.captures(&masked[pos..]) {
                let (table, end) = (c.get(1).unwrap(), c.get(0).unwrap().end());
                if !is_body_tail_ok(&masked[pos + end..])
                    || !usable(table.as_str())
                    || masked[pos + end..]
                        .trim_start_matches(python_space)
                        .starts_with('(')
                {
                    break;
                }
                reads.push((pos + table.start(), table.as_str().to_owned()));
                pos += end;
                if let Some(alias) = P.body_alias.captures(&masked[pos..]) {
                    let end = alias.get(0).unwrap().end();
                    let alias = alias[1].to_lowercase();
                    if !non_tables.contains(&alias) {
                        aliases
                            .entry(alias)
                            .or_insert_with(|| table.as_str().to_owned());
                        pos += end;
                    }
                }
            }
        }
    }
    let mut refs: Vec<(usize, &'static str, String)> = reads
        .into_iter()
        .map(|(pos, name)| (pos, "reads_from", name))
        .collect();
    for (pos, _, name) in writes {
        let name = if name.contains('.') {
            name
        } else {
            aliases.get(&name.to_lowercase()).cloned().unwrap_or(name)
        };
        refs.push((pos, "writes_to", name));
    }
    refs.sort();
    Ok(refs
        .into_iter()
        .map(|(pos, relation, name)| (relation, name, pos))
        .collect())
}
/// `_go_separators`: byte spans of the `GO [n]` batch-separator lines of a
/// T-SQL script (0.9.94, #4651). A bare `go` is a column or alias, not a
/// separator, only when the last non-blank character before it is a comma or
/// the first one after it is a comma or `)`. Not UTF-8: no spans.
fn go_separators(source: &[u8]) -> Result<Vec<(usize, usize)>> {
    let Ok(text) = std::str::from_utf8(source) else {
        return Ok(vec![]);
    };
    let (masked, _) = scan_sql(text);
    // The mask keeps character offsets, not byte offsets: map through them.
    let masked_chars: Vec<char> = masked.chars().collect();
    let mask_index = MaskIndex::new(&masked);
    let text_bytes: Vec<usize> = text
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(text.len()))
        .collect();
    let mut spans = vec![];
    for m in captures(&P.go_line, &masked)? {
        let (whole, go) = (m.get(0).unwrap(), m.get(1).unwrap());
        let mut before = mask_index.char_at(&masked, whole.start()) as isize - 1;
        let mut after = mask_index.char_at(&masked, whole.end());
        while before >= 0 && python_space(masked_chars[before as usize]) {
            before -= 1;
        }
        while after < masked_chars.len() && python_space(masked_chars[after]) {
            after += 1;
        }
        if (before >= 0 && masked_chars[before as usize] == ',')
            || (after < masked_chars.len() && matches!(masked_chars[after], ',' | ')'))
        {
            continue;
        }
        spans.push((
            text_bytes[mask_index.char_at(&masked, go.start())],
            text_bytes[mask_index.char_at(&masked, go.end())],
        ));
    }
    Ok(spans)
}
fn captures<'a>(rx: &Regex, text: &'a str) -> Result<Vec<regex::Captures<'a>>> {
    Ok(rx.captures_iter(text).collect())
}
fn children(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    super::base::each_child(node)
}
fn read(node: Node<'_>, source: &[u8]) -> String {
    String::from_utf8_lossy(&source[node.byte_range()]).into_owned()
}
/// An identifier as the parser spans it. tree-sitter-sql has no T-SQL bracket
/// delimiters, so `[dbo].[Alpha]` reads as `dbo].[Alpha`: labels go through
/// [`clean_ident`] and keys through [`norm_ident`] (0.9.94, #4635); ids keep
/// the text as written.
fn ident(node: Node<'_>, source: &[u8]) -> String {
    read(node, source)
}
fn object(node: Node<'_>, source: &[u8]) -> Option<String> {
    children(node)
        .find(|n| n.kind() == "object_reference")
        .map(|n| ident(n, source))
}
fn reference(node: Node<'_>, source: &[u8]) -> Option<String> {
    let mut found = false;
    for child in children(node) {
        if child.kind() == "keyword_references" {
            found = true;
        } else if found && child.kind() == "object_reference" {
            return Some(ident(child, source));
        }
    }
    None
}
struct Extractor<'a> {
    source: &'a [u8],
    path: String,
    stem: String,
    file_id: String,
    nodes: Vec<Value>,
    edges: Vec<Value>,
    seen: HashSet<String>,
    tables: HashMap<String, String>,
    /// Function/procedure name → id, for trigger `executes` links (0.9.77).
    routines: HashMap<String, String>,
    /// Walked routine id → 1-based line (`structured_routine_lines`,
    /// Graphify 0.9.110 and 0.9.114): recovery drops a walked routine it
    /// knows to be a misread.
    routine_lines: HashMap<String, usize>,
    /// Walked routines whose node holds an ERROR (Graphify 0.9.114, #5349).
    error_routines: HashSet<String>,
}
impl Extractor<'_> {
    fn add_node(&mut self, id: &str, label: &str, line: usize) {
        if self.seen.insert(id.into()) {
            self.nodes.push(json!({"id":id,"label":label,"file_type":"code","source_file":self.path,"source_location":format!("L{line}")}));
            self.edge(&self.file_id.clone(), id, "contains", line);
        }
    }
    fn edge(&mut self, source: &str, target: &str, relation: &str, line: usize) {
        // An empty id is a name the grammar could not read (`_` is all it
        // keeps of a non-ASCII name): never a node or an edge (Graphify
        // 0.9.112, #5250).
        if source.is_empty() || target.is_empty() {
            return;
        }
        self.edges.push(json!({"source":source,"target":target,"relation":relation,"confidence":"EXTRACTED","source_file":self.path,"source_location":format!("L{line}"),"weight":1.0}));
    }
    fn stub(&mut self, name: &str) -> String {
        let id = make_id([name]);
        if !id.is_empty() && self.seen.insert(id.clone()) {
            self.nodes.push(json!({"id":id,"label":clean_ident(name),"file_type":"code","source_file":"","source_location":"","origin_file":self.path}));
        }
        id
    }
    fn resolve(&mut self, name: &str) -> String {
        self.tables
            .get(&norm_ident(name))
            .cloned()
            .unwrap_or_else(|| self.stub(name))
    }
    fn collect_defined(&mut self, node: Node<'_>) {
        if matches!(node.kind(), "create_table" | "create_view")
            && let Some(name) = object(node, self.source).filter(|n| !n.is_empty())
        {
            self.tables.insert(
                norm_ident(&name),
                make_id([self.stem.as_str(), name.as_str()]),
            );
        }
        for child in children(node) {
            self.collect_defined(child);
        }
    }
    fn collect_from_refs(&mut self, node: Node<'_>, caller: &str, cte_names: &HashSet<String>) {
        let mut active = cte_names.clone();
        for child in children(node).filter(|n| n.kind() == "cte") {
            if let Some(n) =
                children(child).find(|n| matches!(n.kind(), "identifier" | "object_reference"))
            {
                active.insert(norm_ident(&ident(n, self.source)));
            }
        }
        if matches!(node.kind(), "from" | "join") {
            // A derived table the grammar cannot parse comes back as an
            // ERROR node holding `( ... )` followed by a relation holding only
            // its alias, which names no table (Graphify 0.9.108, #5147).
            let all = children(node).collect::<Vec<_>>();
            let source = self.source;
            let failed_subquery = |i: usize| {
                i > 0 && all[i - 1].kind() == "ERROR" && {
                    let text = read(all[i - 1], source);
                    text.trim_start().starts_with('(') && text.trim_end().ends_with(')')
                }
            };
            for (i, child) in all.iter().copied().enumerate() {
                // `FROM #work` / `FROM @ids`: the grammar can split the `#`
                // (or `@`) off into an ERROR node before the relation; a
                // session object is no table (Graphify 0.9.110, #5146).
                if child.kind() == "relation"
                    && i > 0
                    && matches!(read(all[i - 1], source).trim(), "#" | "##" | "@")
                {
                    continue;
                }
                if child.kind() != "relation" || failed_subquery(i) {
                    continue;
                }
                // `FROM tbl@link` keeps its database link: a remote table,
                // not the local one (Graphify 0.9.108, #5169).
                let mut table = None;
                let mut link = None;
                for item in children(child) {
                    if item.kind() == "object_reference" {
                        table = Some(ident(item, self.source));
                    } else if item.kind() == "identifier" {
                        let text = read(item, self.source);
                        if text.starts_with('@') {
                            link = Some(text);
                        }
                    }
                }
                if let Some(table) = table.filter(|t| !t.is_empty()) {
                    let name = format!("{table}{}", link.unwrap_or_default());
                    if is_temp(&name) {
                        continue;
                    }
                    if !active.contains(&norm_ident(&name)) {
                        let id = self.resolve(&name);
                        self.edge(caller, &id, "reads_from", child.start_position().row + 1);
                    }
                }
            }
        }
        for child in children(node) {
            self.collect_from_refs(child, caller, &active);
        }
    }
    /// `_table_of`: `(table as written, alias)` of a `relation`, a bare
    /// `from` or a naked object_reference, the three places this grammar
    /// puts a table name. Only `relation` and `from` carry an alias.
    fn table_of(&self, node: Node<'_>) -> (Option<String>, Option<String>) {
        let src = self.source;
        let has_siblings = matches!(node.kind(), "relation" | "from");
        let obj = if has_siblings {
            match children(node).find(|c| c.kind() == "object_reference") {
                Some(obj) => obj,
                None => {
                    // `DELETE p FROM ...`: only the alias is named here.
                    let alias = children(node)
                        .find(|c| c.kind() == "identifier" && !read(*c, src).starts_with('@'))
                        .map(|c| read(c, src));
                    return (None, alias);
                }
            }
        } else if node.kind() == "object_reference" {
            node
        } else {
            return (None, None);
        };
        let name = read(obj, src);
        let mut suffix = String::new();
        let mut alias = None;
        if has_siblings {
            for c in children(node) {
                if c == obj || c.kind() != "identifier" {
                    continue;
                }
                let text = read(c, src);
                if text.starts_with('@') {
                    suffix = text; // a dblink suffix, part of the name
                } else {
                    alias = Some(text); // `dbo.Orders o`
                }
            }
            // `UPDATE o SET ... FROM x o`: the relation is nothing but an
            // alias, a single-part bare name.
            if alias.is_none()
                && !is_temp(&name)
                && node.child_count() == 1
                && obj.child_count() == 1
                && obj.child(0).is_some_and(|c| c.kind() == "identifier")
            {
                return (None, Some(name));
            }
        }
        if !suffix.is_empty() && name.starts_with('@') {
            return (Some(name), alias);
        }
        (Some(format!("{name}{suffix}")), alias)
    }
    /// `_write_table`: the table a DELETE/UPDATE/INSERT/MERGE writes, as
    /// written; a session object (`#t`, `@t`) is returned as such.
    fn write_table(&self, node: Node<'_>) -> Option<String> {
        let src = self.source;
        if node.kind() == "insert" && !children(node).any(|c| c.kind() == "keyword_into") {
            return None;
        }
        // `INSERT INTO ##shared` can split into an ERROR `##` followed by an
        // object_reference `shared`: the marker is a sibling.
        if let Some(first) =
            children(node).find(|c| matches!(c.kind(), "object_reference" | "relation"))
        {
            let mut marker = first.prev_sibling();
            while let Some(m) = marker.filter(|m| m.kind().starts_with("keyword_")) {
                marker = m.prev_sibling();
            }
            if marker.is_some_and(|m| matches!(read(m, src).trim(), "#" | "##" | "@")) {
                return Some(format!("#{}", read(first, src).trim()));
            }
        }
        let target =
            children(node).find(|c| matches!(c.kind(), "relation" | "object_reference" | "from"));
        let (table, alias) = target.map_or((None, None), |t| self.table_of(t));
        if table.is_some() {
            return table;
        }
        let stmt = node.parent();
        if target.is_none() {
            // `DELETE FROM dbo.T`: the table is in the sibling FROM.
            for clause in stmt
                .into_iter()
                .flat_map(children)
                .filter(|c| c.kind() == "from")
            {
                for rel in children(clause) {
                    if matches!(rel.kind(), "object_reference" | "relation") {
                        return self.table_of(rel).0;
                    }
                }
            }
            return None;
        }
        // Only an alias was named (`UPDATE o SET ... FROM x o`): the table is
        // the FROM relation that declares it, inside the write or beside it.
        let stmt = stmt?;
        let alias = alias?;
        for scope in [node, stmt] {
            for clause in children(scope).filter(|c| matches!(c.kind(), "from" | "join")) {
                for rel in
                    children(clause).filter(|r| clause.kind() == "from" || r.kind() == "relation")
                {
                    if let (Some(table), Some(rel_alias)) = self.table_of(rel)
                        && rel_alias.to_lowercase() == alias.to_lowercase()
                    {
                        return Some(table);
                    }
                }
            }
        }
        None
    }
    /// `_walk_writes` (Graphify 0.9.110, #5146): `writes_to` for the writes
    /// of a structurally parsed routine (DELETE/UPDATE/INSERT/MERGE and
    /// `SELECT ... INTO`), which the masked-text scan never sees.
    fn walk_writes(&mut self, node: Node<'_>, caller: &str) {
        if matches!(node.kind(), "delete" | "update" | "insert" | "merge") {
            if let Some(table) = self
                .write_table(node)
                .filter(|t| !t.is_empty() && !is_temp(t))
            {
                let target = self.resolve(&table);
                self.edge(caller, &target, "writes_to", node.start_position().row + 1);
            }
        } else if node.kind() == "statement" {
            // `SELECT ... INTO <table>`: the keyword and the target are
            // siblings of `select`.
            let all = children(node).collect::<Vec<_>>();
            if let Some(i) = all.iter().position(|c| c.kind() == "keyword_into")
                && let Some(target) = all[i + 1..]
                    .iter()
                    .find(|c| c.kind() == "select_expression")
            {
                let table = read(*target, self.source).trim().to_string();
                if !table.is_empty() && !is_temp(&table) {
                    let id = self.resolve(&table);
                    self.edge(caller, &id, "writes_to", all[i].start_position().row + 1);
                }
            }
        }
        for child in children(node).collect::<Vec<_>>() {
            self.walk_writes(child, caller);
        }
    }
    /// Remove a node and every edge touching it (a misread the recovery
    /// replaces).
    fn drop_node(&mut self, id: &str) {
        self.nodes.retain(|n| n["id"] != id);
        self.edges
            .retain(|e| e["source"] != id && e["target"] != id);
        self.routine_lines.remove(id);
        self.seen.remove(id);
    }
    fn walk(&mut self, node: Node<'_>) -> Result<()> {
        let line = node.start_position().row + 1;
        match node.kind() {
            "create_table" => {
                if let Some(name) = object(node, self.source).filter(|n| !n.is_empty()) {
                    let id = make_id([self.stem.as_str(), name.as_str()]);
                    self.add_node(&id, &clean_ident(&name), line);
                    self.tables.insert(norm_ident(&name), id.clone());
                    for col in children(node).filter(|n| n.kind() == "column_definitions") {
                        let has_error = children(col).any(|n| n.kind() == "ERROR");
                        let mut seen_refs = HashSet::new();
                        for cd in children(col) {
                            let mut refs = vec![];
                            if cd.kind() == "column_definition" {
                                if let Some(r) = reference(cd, self.source) {
                                    refs.push(r);
                                }
                            } else if cd.kind() == "constraints" {
                                for constraint in children(cd).filter(|n| n.kind() == "constraint")
                                {
                                    if let Some(r) = reference(constraint, self.source) {
                                        refs.push(r);
                                    }
                                }
                            }
                            for r in refs.into_iter().filter(|r| !r.is_empty()) {
                                let target = self.resolve(&r);
                                self.edge(&id, &target, "references", line);
                                seen_refs.insert(norm_ident(&r));
                            }
                        }
                        if has_error {
                            let text = read(col, self.source);
                            for c in captures(&P.references, &text)? {
                                let r = &c[1];
                                if seen_refs.insert(norm_ident(r)) {
                                    let target = self.resolve(r);
                                    self.edge(&id, &target, "references", line);
                                }
                            }
                        }
                    }
                }
            }
            "create_view" | "create_function" | "create_procedure" => {
                if let Some(name) = object(node, self.source).filter(|n| !n.is_empty()) {
                    // A DO block running dollar-quoted SQL right before a
                    // top-level CREATE FUNCTION can merge both into one node
                    // anchored at the DO block: a routine's line is that of
                    // its own name (Graphify 0.9.130, #6046).
                    let line = match node.kind() {
                        "create_view" => line,
                        _ => children(node)
                            .find(|n| n.kind() == "object_reference")
                            .map_or(line, |r| r.start_position().row + 1),
                    };
                    let id = make_id([self.stem.as_str(), name.as_str()]);
                    let label = if node.kind() == "create_view" {
                        clean_ident(&name)
                    } else {
                        format!("{}()", clean_ident(&name))
                    };
                    self.add_node(&id, &label, line);
                    if node.kind() == "create_view" {
                        self.tables.insert(norm_ident(&name), id.clone());
                    } else {
                        self.routines.insert(norm_ident(&name), id.clone());
                        self.routine_lines.insert(id.clone(), line);
                    }
                    self.collect_from_refs(node, &id, &HashSet::new());
                    if node.kind() != "create_view" {
                        self.walk_writes(node, &id);
                        if node.has_error() {
                            self.error_routines.insert(id.clone());
                        }
                    }
                }
            }
            "alter_table" => {
                if let Some(name) = object(node, self.source).filter(|n| !n.is_empty()) {
                    let key = norm_ident(&name);
                    let id = if let Some(id) = self.tables.get(&key) {
                        id.clone()
                    } else {
                        let id = self.stub(&name);
                        self.tables.insert(key, id.clone());
                        id
                    };
                    for child in children(node).filter(|n| n.kind() == "add_constraint") {
                        for constraint in children(child).filter(|n| n.kind() == "constraint") {
                            if let Some(r) =
                                reference(constraint, self.source).filter(|r| !r.is_empty())
                            {
                                let target = self.resolve(&r);
                                self.edge(&id, &target, "references", line);
                            }
                        }
                    }
                }
            }
            "create_trigger" => {
                let (mut trigger, mut table) = (None::<String>, None::<String>);
                let (mut after_trigger, mut after_on) = (false, false);
                let (mut routine, mut after_execute) = (None::<String>, false);
                for c in children(node) {
                    if c.kind() == "keyword_trigger" {
                        after_trigger = true;
                    } else if after_trigger && trigger.is_none() && c.kind() == "object_reference" {
                        trigger = Some(ident(c, self.source));
                    // The subject table follows ON (`... AFTER INSERT ON users`),
                    // not FOR: `FOR EACH ROW` carries no table (0.9.71).
                    } else if c.kind() == "keyword_on" {
                        after_on = true;
                    } else if after_on && table.is_none() && c.kind() == "object_reference" {
                        table = Some(ident(c, self.source));
                    // The routine follows EXECUTE FUNCTION/PROCEDURE; the ON
                    // table is already captured by then (0.9.77).
                    } else if c.kind() == "keyword_execute" {
                        after_execute = true;
                    } else if after_execute && routine.is_none() && c.kind() == "object_reference" {
                        routine = Some(ident(c, self.source));
                    }
                }
                if let Some(name) = trigger.filter(|n| !n.is_empty()) {
                    let id = make_id([self.stem.as_str(), name.as_str()]);
                    self.add_node(&id, &name, line);
                    if let Some(t) = table.filter(|t| !t.is_empty()) {
                        let target = self.resolve(&t);
                        self.edge(&id, &target, "triggers", line);
                    }
                    // Only a routine defined earlier in this file binds; an
                    // unknown one fails closed instead of minting a stub.
                    if let Some(target) = routine
                        .filter(|r| !r.is_empty())
                        .and_then(|r| self.routines.get(&norm_ident(&r)).cloned())
                    {
                        self.edge(&id, &target, "executes", line);
                    }
                }
            }
            "create_index" => {
                let (mut index, mut table) = (None::<String>, None::<String>);
                let mut after_on = false;
                for c in children(node) {
                    if c.kind() == "keyword_on" {
                        after_on = true;
                    } else if !after_on
                        && index.is_none()
                        && matches!(c.kind(), "identifier" | "literal")
                    {
                        index = Some(read(c, self.source).trim_matches(['"', '`']).into());
                    } else if after_on && table.is_none() && c.kind() == "object_reference" {
                        table = Some(ident(c, self.source));
                    }
                }
                if let Some(name) = index.filter(|n| !n.is_empty()) {
                    let id = make_id([self.stem.as_str(), name.as_str()]);
                    self.add_node(&id, &name, line);
                    if let Some(t) = table.filter(|t| !t.is_empty()) {
                        let target = self.resolve(&t);
                        self.edge(&id, &target, "indexes", line);
                    }
                }
            }
            "fb_proc_or_trigger" => {
                let text = read(node, self.source);
                if let Some(c) = P.fb.captures(&text) {
                    let name = &c[2];
                    let trigger = c[1].to_uppercase() == "TRIGGER";
                    let id = make_id([self.stem.as_str(), name]);
                    let label = if trigger {
                        name.into()
                    } else {
                        format!("{name}()")
                    };
                    self.add_node(&id, &label, line);
                    if trigger && let Some(c) = P.for_table.captures(&text) {
                        let target = self.resolve(&c[1]);
                        self.edge(&id, &target, "triggers", line);
                    }
                    let mut non_tables: HashSet<String> = [
                        "select", "where", "set", "dual", "null", "true", "false", "first", "skip",
                        "rows", "next", "only", "lateral",
                    ]
                    .into_iter()
                    .map(str::to_string)
                    .collect();
                    for c in captures(&P.cte, &text)? {
                        non_tables.insert(norm_ident(&c[1]));
                    }
                    let mut seen = HashSet::new();
                    for rx in [&P.reads, &P.update] {
                        for c in captures(rx, &text)? {
                            let key = norm_ident(&c[1]);
                            if !non_tables.contains(&key) && seen.insert(key) {
                                let target = self.resolve(&c[1]);
                                self.edge(&id, &target, "reads_from", line);
                            }
                        }
                    }
                }
            }
            _ => (),
        }
        for child in children(node) {
            self.walk(child)?;
        }
        Ok(())
    }
}
pub fn extract_sql(path: &Path, content: Option<&[u8]>) -> Result<Value> {
    let owned;
    let source = if let Some(content) = content {
        content
    } else {
        owned = match super::base::read_source_bytes(path, true) {
            Ok(bytes) => bytes,
            Err(e) => {
                return Ok(json!({"nodes":[],"edges":[],"error":io_compat::read_error(&e,path)}));
            }
        };
        &owned[..]
    };
    let mut parser = tree_sitter::Parser::new();
    if let Err(e) = parser.set_language(&graphicle_tree_sitter_sql::LANGUAGE.into()) {
        return Ok(json!({"nodes":[],"edges":[],"error":e.to_string()}));
    }
    // `GO` is not SQL; as `;` (same length, so offsets and lines hold) it ends
    // the statement (0.9.94, #4651). Names are still read from the original.
    let separators = go_separators(source)?;
    let patched;
    let parsed = if separators.is_empty() {
        source
    } else {
        let mut bytes = source.to_vec();
        for (start, end) in separators {
            bytes[start] = b';';
            bytes[start + 1..end].fill(b' ');
        }
        patched = bytes;
        &patched[..]
    };
    let Some(tree) = crate::extractors::base::parse_within_depth(&mut parser, parsed) else {
        return Ok(json!({"nodes":[],"edges":[],"error":"SQL parse cancelled"}));
    };
    let root = tree.root_node();
    let path = fsutil::path_string(path);
    let file_id = make_id([path.as_str()]);
    let mut extractor = Extractor {
        source,
        path: path.clone(),
        stem: file_stem(Path::new(&path)),
        file_id: file_id.clone(),
        nodes: vec![
            json!({"id":file_id,"label":Path::new(&path).file_name().map(|s|s.to_string_lossy()).unwrap_or_default(),"file_type":"code","source_file":path,"source_location":null}),
        ],
        edges: vec![],
        seen: HashSet::from([file_id]),
        tables: HashMap::new(),
        routines: HashMap::new(),
        routine_lines: HashMap::new(),
        error_routines: HashSet::new(),
    };
    extractor.collect_defined(root);
    let text = String::from_utf8_lossy(source);
    // A CREATE TABLE the grammar failed on (0.9.95, #4613) sits in an ERROR
    // node and never reaches the pre-pass: register the recovered names from
    // the masked source so references resolve to the real id. The node itself
    // is emitted with the recovered routines and triggers below.
    if root.has_error() {
        let (masked, spans) = scan_sql(&text);
        let mask_index = MaskIndex::new(&masked);
        for c in captures(&P.table_recovery, &masked)? {
            let pos = c.get(0).unwrap().start();
            let character = mask_index.char_at(&masked, pos);
            if in_masked_span(character, &spans) {
                continue;
            }
            extractor
                .tables
                .entry(norm_ident(&c[1]))
                .or_insert_with(|| make_id([extractor.stem.as_str(), &c[1]]));
        }
    }
    // Mirror case (PR #3020, adapted): `REFERENCES "public"."users"` binds to an
    // explicit unqualified `CREATE TABLE "users"`. This runs before the secondary
    // bare-name aliases so a `"other"."users"` definition never captures it, and
    // explicit `public.x` definitions are never shadowed.
    let bare: Vec<(String, String)> = extractor
        .tables
        .iter()
        .filter(|(key, _)| !key.contains('.'))
        .map(|(key, id)| (format!("{DEFAULT_SCHEMA}.{key}"), id.clone()))
        .collect();
    for (qualified, id) in bare {
        extractor.tables.entry(qualified).or_insert(id);
    }
    let mut candidates: HashMap<String, Option<String>> = HashMap::new();
    for (key, id) in &extractor.tables {
        if let Some((_, bare)) = key.rsplit_once('.') {
            let value = candidates
                .entry(bare.into())
                .or_insert_with(|| Some(id.clone()));
            if value.as_ref() != Some(id) {
                *value = None;
            }
        }
    }
    for (key, value) in candidates {
        if let Some(id) = value {
            extractor.tables.entry(key).or_insert(id);
        }
    }
    for stmt in children(root) {
        match stmt.kind() {
            "statement" => {
                for child in children(stmt) {
                    extractor.walk(child)?;
                }
            }
            // "block": a bare `BEGIN;` before `DO $$ ... END $$;` closes on the
            // DO body's END, so the DDL before it sits under a block (#3886).
            "transaction"
            | "block"
            | "fb_proc_or_trigger"
            | "set_term"
            | "declare_external_function"
            | "ERROR" => extractor.walk(stmt)?,
            _ => (),
        }
    }
    let mut emitted: HashSet<(String, String)> = extractor
        .edges
        .iter()
        .filter(|e| e["relation"] == "references")
        .map(|e| {
            (
                e["source"].as_str().unwrap().into(),
                e["target"].as_str().unwrap().into(),
            )
        })
        .collect();
    for c in captures(&P.table, &text)? {
        let Some(table_id) = extractor.tables.get(&norm_ident(&c[1])).cloned() else {
            continue;
        };
        let pos = c.get(0).unwrap().start();
        let line = text[..pos].bytes().filter(|b| *b == b'\n').count() + 1;
        let tail = &text[pos..];
        let end = P.end.find(&tail[1..]);
        let block = if let Some(end) = end {
            &tail[..end.start() + 1]
        } else {
            tail
        };
        for c in captures(&P.references, block)? {
            let target = extractor.resolve(&c[1]);
            if emitted.insert((table_id.clone(), target.clone())) {
                extractor.edge(&table_id, &target, "references", line);
            }
        }
    }
    if root.has_error() {
        let (masked, spans) = scan_sql(&text);
        let mask_index = MaskIndex::new(&masked);
        let line_of = |pos: usize| mask_index.line_of(pos);
        let routine_matches = captures(&P.routines, &masked)?
            .into_iter()
            .filter(|c| {
                let character = mask_index.char_at(&masked, c.get(0).unwrap().start());
                !in_masked_span(character, &spans)
            })
            .collect::<Vec<_>>();
        // Every routine the scan finds, by line: a walked routine on a
        // CREATE's line is a misread only when no match there carries its id
        // (Graphify 0.9.114, #5236).
        let mut recovered_on_line: HashMap<usize, HashSet<String>> = HashMap::new();
        for c in &routine_matches {
            recovered_on_line
                .entry(line_of(c.get(0).unwrap().start()))
                .or_default()
                .insert(make_id([extractor.stem.as_str(), &c[1]]));
        }
        for c in &routine_matches {
            let pos = c.get(0).unwrap().start();
            let name = &c[1];
            let line = line_of(pos);
            let id = make_id([extractor.stem.as_str(), name]);
            // A T-SQL header can partially parse with a misread name; the
            // walk then minted a second routine with its own copy of the
            // edges (#5236): drop it and let this match own the node.
            let mut dups = extractor
                .routine_lines
                .iter()
                .filter(|(nid, ln)| **ln == line && !recovered_on_line[&line].contains(*nid))
                .map(|(nid, _)| nid.clone())
                .collect::<Vec<_>>();
            dups.sort();
            for dup in dups {
                extractor.drop_node(&dup);
                extractor.routines.retain(|_, v| *v != dup);
            }
            // A routine the tree parsed cleanly keeps its tree-based edges;
            // one whose node holds an ERROR is scanned too, adding only the
            // edges the walk missed (Graphify 0.9.114, #5349).
            let from_tree = extractor.seen.contains(&id);
            extractor.add_node(&id, &format!("{}()", clean_ident(name)), line);
            if from_tree && !extractor.error_routines.contains(&id) {
                continue;
            }
            // The body, read as text (0.9.94, #4635): tree-sitter-sql has no
            // procedure production.
            let start = c.get(0).unwrap().end();
            let end = find_body_end(&masked, start).unwrap_or(masked.len());
            let mut seen_refs: HashSet<(&str, String)> = extractor
                .edges
                .iter()
                .filter(|e| e["source"] == id.as_str())
                .filter_map(|e| {
                    let relation = match e["relation"].as_str()? {
                        "reads_from" => "reads_from",
                        "writes_to" => "writes_to",
                        _ => return None,
                    };
                    Some((relation, e["target"].as_str()?.to_string()))
                })
                .collect();
            for (relation, table, offset) in routine_body_refs(&masked[start..end], false)? {
                let target = match extractor.tables.get(&norm_ident(&table)).cloned() {
                    Some(target) => target,
                    None => extractor.stub(&clean_ident(&table)),
                };
                if !seen_refs.insert((relation, target.clone())) {
                    continue;
                }
                let line = line_of(start + offset);
                extractor.edge(&id, &target, relation, line);
            }
        }
        // Oracle packages (Graphify 0.9.110, #5168): a CREATE PACKAGE [BODY]
        // has no grammar production and its members carry no CREATE. One
        // node per package-level subprogram, each scoped to its own END.
        // Bodies before specs, so a member carries its definition's line.
        let mut packages = captures(&P.package, &masked)?
            .into_iter()
            .filter(|c| {
                let character = mask_index.char_at(&masked, c.get(0).unwrap().start());
                !in_masked_span(character, &spans)
            })
            .collect::<Vec<_>>();
        packages.sort_by_key(|c| !resolve_package_match(c).0);
        let mut member_refs: HashMap<String, HashSet<(&str, String)>> = HashMap::new();
        for c in &packages {
            let whole = c.get(0).unwrap();
            let (is_body, package, head_end) = resolve_package_match(c);
            let package_id = make_id([extractor.stem.as_str(), package]);
            let package_line = line_of(whole.start());
            extractor.add_node(&package_id, &clean_ident(package), package_line);
            let limit = find_body_end(&masked, head_end).unwrap_or(masked.len());
            let limit_line = line_of(limit);
            for (member, pos, span, is_def) in package_members(&masked, head_end, limit)? {
                if is_body && !is_def {
                    continue;
                }
                let member_id = make_id([extractor.stem.as_str(), &format!("{package}.{member}")]);
                // A member the walk read as a top-level routine (newer
                // grammars) is a plain duplicate inside the package span.
                let plain = make_id([extractor.stem.as_str(), member.as_str()]);
                if plain != member_id
                    && extractor
                        .routine_lines
                        .get(&plain)
                        .is_some_and(|ln| package_line <= *ln && *ln <= limit_line)
                {
                    extractor.drop_node(&plain);
                }
                // Overloads share one node.
                if extractor.seen.insert(member_id.clone()) {
                    let member_line = line_of(pos);
                    extractor.nodes.push(json!({"id": member_id, "label": format!("{}.{member}()", clean_ident(package)), "file_type": "code", "source_file": extractor.path, "source_location": format!("L{member_line}")}));
                    extractor.edge(&package_id, &member_id, "contains", member_line);
                }
                let Some((body_start, body_end)) = span else {
                    continue;
                };
                for (relation, table, offset) in
                    routine_body_refs(&masked[body_start..body_end], true)?
                {
                    let target = match extractor.tables.get(&norm_ident(&table)).cloned() {
                        Some(target) => target,
                        None => extractor.stub(&clean_ident(&table)),
                    };
                    if !member_refs
                        .entry(member_id.clone())
                        .or_default()
                        .insert((relation, target.clone()))
                    {
                        continue;
                    }
                    extractor.edge(&member_id, &target, relation, line_of(body_start + offset));
                }
            }
        }
        // `_TRIGGER_RECOVERY_RX` (0.9.71): a trigger whose procedural body
        // broke the parse is recovered with the table it fires ON, unless a
        // cleanly parsed trigger already owns the id.
        for c in captures(&P.triggers, &masked)? {
            let pos = c.get(0).unwrap().start();
            let character = mask_index.char_at(&masked, pos);
            if in_masked_span(character, &spans) {
                continue;
            }
            let name = c[1].to_string();
            let id = make_id([extractor.stem.as_str(), name.as_str()]);
            if extractor.seen.contains(&id) {
                continue;
            }
            let line = line_of(pos);
            extractor.add_node(&id, &name, line);
            let target = extractor.resolve(&c[2]);
            extractor.edge(&id, &target, "triggers", line);
        }
        // Tables the grammar dropped into an ERROR node (0.9.95, #4613),
        // registered above; a cleanly parsed table keeps its walked node. The
        // label is cleaned, the id keyed off the raw name.
        for c in captures(&P.table_recovery, &masked)? {
            let pos = c.get(0).unwrap().start();
            let character = mask_index.char_at(&masked, pos);
            if in_masked_span(character, &spans) {
                continue;
            }
            let line = line_of(pos);
            let id = make_id([extractor.stem.as_str(), &c[1]]);
            extractor.add_node(&id, &clean_ident(&c[1]), line);
        }
    }
    Ok(json!({"nodes":extractor.nodes,"edges":extractor.edges}))
}
#[cfg(test)]
mod tests {
    fn extract(sql: &str) -> serde_json::Value {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("schema.sql");
        std::fs::write(&path, sql).unwrap();
        super::extract_sql(&path, None).unwrap()
    }
    fn references(result: &serde_json::Value) -> Vec<(String, String)> {
        result["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["relation"] == "references")
            .map(|e| {
                (
                    e["source"].as_str().unwrap().into(),
                    e["target"].as_str().unwrap().into(),
                )
            })
            .collect()
    }

    #[test]
    fn default_schema_qualified_reference_binds_to_unqualified_table() {
        let result = extract(
            "CREATE TABLE \"companies\"(id int primary key);\nCREATE TABLE \"users\"(id int, company_id int, FOREIGN KEY (company_id) REFERENCES \"public\".\"companies\"(\"id\"));\n",
        );
        let ids: Vec<&str> = result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        assert!(
            !ids.iter().any(|id| id.ends_with("_public_companies")),
            "{ids:?}"
        );
        let edges = references(&result);
        assert_eq!(edges.len(), 1, "{edges:?}");
        assert!(
            edges[0].0.ends_with("_users") && edges[0].1.ends_with("_companies"),
            "{edges:?}"
        );
        // A different schema still refuses to bind and keeps its stub.
        let other = extract(
            "CREATE TABLE \"companies\"(id int primary key);\nCREATE TABLE \"users\"(id int, company_id int, FOREIGN KEY (company_id) REFERENCES \"other\".\"companies\"(\"id\"));\n",
        );
        let edges = references(&other);
        assert_eq!(edges.len(), 1, "{edges:?}");
        assert_eq!(edges[0].1, "other_companies", "{edges:?}");
        // A bare alias of a definition in another schema is not an unqualified
        // definition: `"public"."order"` keeps its stub instead of binding to
        // `"space name"."order"` (pg_introspect view DDL).
        let aliased = extract(
            "CREATE TABLE \"space name\".\"order\" (id INT);\nCREATE VIEW \"space name\".\"View\" AS SELECT * FROM \"public\".\"order\";\n",
        );
        let reads: Vec<(&str, &str)> = aliased["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["relation"] == "reads_from")
            .map(|e| (e["source"].as_str().unwrap(), e["target"].as_str().unwrap()))
            .collect();
        assert_eq!(reads.len(), 1, "{reads:?}");
        assert_eq!(reads[0].1, "public_order", "{reads:?}");
    }

    // Issue #2712 / PR #2716: `[dbo].[Alpha]` used to be labelled `dbo].[Alpha`.
    #[test]
    /// Graphify 0.9.94 (#4635): T-SQL bracketed names are unbracketed in labels
    /// (`[dbo].[Alpha]` is `dbo.Alpha`), keyed alike for resolution, and ids
    /// keep coming from the text as written.
    fn bracket_delimited_tsql_names_are_unbracketed_in_labels() {
        let result = extract(
            "CREATE TABLE [dbo].[Alpha](id INT);\nCREATE TABLE [dbo].[Beta](a_id INT REFERENCES [dbo].[Alpha](id), g INT REFERENCES [Gamma](id), d INT REFERENCES dbo.[Delta](id));\nCREATE VIEW [dbo].[V] AS SELECT * FROM [dbo].[Alpha];\n",
        );
        let nodes: Vec<(&str, &str)> = result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| (n["id"].as_str().unwrap(), n["label"].as_str().unwrap()))
            .collect();
        let labels: Vec<&str> = nodes.iter().map(|(_, l)| *l).collect();
        assert_eq!(
            labels,
            [
                "schema.sql",
                "dbo.Alpha",
                "dbo.Beta",
                "Gamma",
                "dbo.Delta",
                "dbo.V"
            ],
            "{nodes:?}"
        );
        assert!(
            nodes.iter().any(|(id, _)| id.ends_with("_dbo_alpha")),
            "{nodes:?}"
        );
        let edges = references(&result);
        assert_eq!(edges.len(), 3, "{edges:?}");
        assert!(
            edges[0].0.ends_with("_dbo_beta") && edges[0].1.ends_with("_dbo_alpha"),
            "{edges:?}"
        );
        assert_eq!(
            (edges[1].1.as_str(), edges[2].1.as_str()),
            ("gamma", "dbo_delta")
        );
        let reads: Vec<_> = result["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["relation"] == "reads_from")
            .map(|e| e["target"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(reads.len(), 1, "{reads:?}");
        assert!(reads[0].ends_with("_dbo_alpha"), "{reads:?}");
    }

    #[test]
    fn grammar_matches_the_pinned_python_package() {
        let language: tree_sitter::Language = graphicle_tree_sitter_sql::LANGUAGE.into();
        assert_eq!(language.abi_version(), 15);
        assert_eq!(language.node_kind_count(), 729);
        assert_eq!(language.parse_state_count(), 17329);
    }
}
