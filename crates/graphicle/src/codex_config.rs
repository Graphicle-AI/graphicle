//! Codex's MCP servers in its `config.toml` (`[mcp_servers.<name>]` tables),
//! read and changed as text: the runtime has no TOML dependency, and these
//! changes touch only the named tables, so every other line of the file
//! stays as it was.
//!
//! `graphicle connect codex` adds its entry through the Codex CLI when it is
//! installed (`codex mcp add`); without the CLI (the Codex IDE extension
//! keeps its own copy of it) the table is written here, between marker
//! comments. Either way `graphicle disconnect` removes the table here.
use std::path::{Path, PathBuf};

/// The line before a table Graphicle wrote.
pub const START: &str =
    "# graphicle-start (added by graphicle connect; graphicle disconnect removes it)";
/// The line after it.
pub const END: &str = "# graphicle-end";

/// Codex's configuration file: `$CODEX_HOME/config.toml`, else
/// `~/.codex/config.toml`.
pub fn config_path(codex_home: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    codex_home
        .map(Path::to_path_buf)
        .or_else(|| home.map(|home| home.join(".codex")))
        .map(|folder| folder.join("config.toml"))
}

/// One `[mcp_servers.<name>]` table: its lines `start..end` (its header to
/// its last value line, its subtables included), and the server it names.
#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    pub name: String,
    pub start: usize,
    pub end: usize,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
}

impl Table {
    /// The entry as a JSON MCP entry (`command`, `args`), to compare.
    pub fn entry(&self) -> serde_json::Value {
        serde_json::json!({"command": self.command, "args": self.args})
    }
}

/// How a line of the file reads, as far as tables go.
#[derive(Debug, PartialEq)]
enum Line {
    /// `[a.b]` or `[[a.b]]`: the dotted key's parts.
    Header(Vec<String>),
    /// A line starting a key/value outside any multi-line string, array or
    /// inline table.
    Content,
    /// A line continuing an open multi-line string, array or inline table.
    Continuation,
    /// A blank or comment line outside any value.
    Blank,
}

/// Classify every line of `text`, following multi-line strings and arrays
/// so that a line inside a value is never taken for a header or new key.
fn classify(text: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    // Open multi-line string delimiter, and the depth of open arrays and
    // inline tables, carried from line to line.
    let mut open: Option<&'static str> = None;
    let mut depth = 0usize;
    for line in text.split('\n') {
        if open.is_some() || depth > 0 {
            lines.push(Line::Continuation);
            scan(line, &mut open, &mut depth);
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            lines.push(Line::Blank);
            continue;
        }
        if trimmed.starts_with('[')
            && let Some(parts) = header(trimmed)
        {
            lines.push(Line::Header(parts));
            continue;
        }
        lines.push(Line::Content);
        scan(line, &mut open, &mut depth);
    }
    lines
}

/// Follow strings, comments and brackets through one line.
fn scan(line: &str, open: &mut Option<&'static str>, depth: &mut usize) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(delimiter) = *open {
            // Bytes, not `line[i..]`: inside a string `i` steps one byte at
            // a time and can stop inside a multi-byte character.
            if bytes[i..].starts_with(delimiter.as_bytes()) {
                // TOML allows one or two extra quotes immediately before the
                // closing triple delimiter (4 or 5 consecutive quotes total).
                let quote = delimiter.as_bytes()[0];
                let mut run = 3;
                while run < 5 && bytes.get(i + run) == Some(&quote) {
                    run += 1;
                }
                *open = None;
                i += run;
            } else {
                if delimiter == "\"\"\"" && bytes[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            continue;
        }
        match bytes[i] {
            b'#' => return,
            b'"' if bytes[i..].starts_with(b"\"\"\"") => {
                *open = Some("\"\"\"");
                i += 3;
            }
            b'\'' if bytes[i..].starts_with(b"'''") => {
                *open = Some("'''");
                i += 3;
            }
            b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1;
            }
            b'\'' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'\'' {
                    i += 1;
                }
                i += 1;
            }
            b'[' | b'{' => {
                *depth += 1;
                i += 1;
            }
            b']' | b'}' => {
                *depth = depth.saturating_sub(1);
                i += 1;
            }
            _ => i += 1,
        }
    }
}

/// The dotted key of a table header line, `None` when it is not one.
fn header(trimmed: &str) -> Option<Vec<String>> {
    let (array, mut remaining) = match trimmed.strip_prefix("[[") {
        Some(rest) => (true, rest.trim_start()),
        None => (false, trimmed.strip_prefix('[')?.trim_start()),
    };
    let mut parts = Vec::new();
    loop {
        let (part, after) = key(remaining)?;
        parts.push(part);
        let after = after.trim_start();
        if let Some(rest) = after.strip_prefix('.') {
            remaining = rest.trim_start();
        } else {
            let rest = if array {
                after.strip_prefix("]]")?
            } else {
                after.strip_prefix(']')?
            };
            let rest = rest.trim();
            return (rest.is_empty() || rest.starts_with('#')).then_some(parts);
        }
    }
}

/// One key (bare, "basic" or 'literal') at the start of `text`, and the rest.
fn key(text: &str) -> Option<(String, &str)> {
    if text.starts_with('"') || text.starts_with('\'') {
        return string(text);
    }
    let end = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or(text.len());
    (end > 0).then(|| (text[..end].to_string(), &text[end..]))
}

/// One TOML string (basic or literal, on one line) at the start of `text`,
/// and the rest.
fn string(text: &str) -> Option<(String, &str)> {
    if let Some(rest) = text.strip_prefix('\'') {
        let end = rest.find('\'')?;
        return Some((rest[..end].to_string(), &rest[end + 1..]));
    }
    let rest = text.strip_prefix('"')?;
    let mut value = String::new();
    let mut chars = rest.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((value, &rest[i + 1..])),
            '\\' => {
                let (_, escape) = chars.next()?;
                match escape {
                    'b' => value.push('\u{8}'),
                    't' => value.push('\t'),
                    'n' => value.push('\n'),
                    'f' => value.push('\u{c}'),
                    'r' => value.push('\r'),
                    'e' => value.push('\u{1b}'),
                    '"' => value.push('"'),
                    '\\' => value.push('\\'),
                    'u' | 'U' => {
                        let width = if escape == 'u' { 4 } else { 8 };
                        let mut code = String::new();
                        for _ in 0..width {
                            code.push(chars.next()?.1);
                        }
                        value.push(char::from_u32(u32::from_str_radix(&code, 16).ok()?)?);
                    }
                    _ => return None,
                }
            }
            c => value.push(c),
        }
    }
    None
}

/// An array of one-line strings, `["a", 'b']`, possibly over several lines.
fn string_array(text: &str) -> Option<Vec<String>> {
    let mut rest = text.trim_start().strip_prefix('[')?;
    let mut values = Vec::new();
    loop {
        rest = skip_space(rest);
        if let Some(after) = rest.strip_prefix(']') {
            return skip_space(after).is_empty().then_some(values);
        }
        let (value, after) = string(rest)?;
        values.push(value);
        rest = skip_space(after);
        if let Some(after) = rest.strip_prefix(',') {
            rest = after;
        } else if !rest.starts_with(']') {
            return None;
        }
    }
}

/// `text` from its first character that is not white space or in a comment.
fn skip_space(mut text: &str) -> &str {
    loop {
        text = text.trim_start();
        match text.strip_prefix('#') {
            Some(comment) => text = comment.split_once('\n').map_or("", |(_, rest)| rest),
            None => return text,
        }
    }
}

/// The `[mcp_servers.<name>]` tables of `text`, in order.
pub fn tables(text: &str) -> Vec<Table> {
    let lines: Vec<&str> = text.split('\n').collect();
    let kinds = classify(text);
    let mut found: Vec<Table> = Vec::new();
    let mut i = 0;
    while i < kinds.len() {
        let Line::Header(parts) = &kinds[i] else {
            i += 1;
            continue;
        };
        if parts.len() != 2 || parts[0] != "mcp_servers" {
            i += 1;
            continue;
        }
        let name = parts[1].clone();
        let start = i;
        let mut end = i + 1;
        let mut j = i + 1;
        while j < kinds.len() {
            match &kinds[j] {
                Line::Header(other)
                    if !(other.len() > 2 && other[0] == "mcp_servers" && other[1] == name) =>
                {
                    break;
                }
                Line::Blank => {}
                _ => end = j + 1,
            }
            j += 1;
        }
        let (command, args) = server(&lines[start + 1..end], &kinds[start + 1..end]);
        found.push(Table {
            name,
            start,
            end,
            command,
            args,
        });
        i = j;
    }
    found
}

/// `command` and `args` of a table's own lines (before any subtable).
fn server(lines: &[&str], kinds: &[Line]) -> (Option<String>, Option<Vec<String>>) {
    let (mut command, mut args) = (None, None);
    let mut i = 0;
    while i < lines.len() {
        match kinds[i] {
            Line::Header(_) => break,
            Line::Blank | Line::Continuation => {
                i += 1;
                continue;
            }
            Line::Content => {}
        }
        // A value that goes on over the next lines, while still inside an open
        // multi-line string, array or inline table.
        let mut next = i + 1;
        while next < lines.len() && matches!(kinds[next], Line::Continuation) {
            next += 1;
        }
        if let Some((name, rest)) = key(lines[i].trim_start())
            && let Some(value) = rest.trim_start().strip_prefix('=')
        {
            let mut text = value.to_string();
            for line in &lines[i + 1..next] {
                text.push('\n');
                text.push_str(line);
            }
            match name.as_str() {
                "command" => {
                    command = string(text.trim())
                        .and_then(|(value, rest)| skip_space(rest).is_empty().then_some(value));
                }
                "args" => args = string_array(&text),
                _ => {}
            }
        }
        i = next;
    }
    (command, args)
}

/// Whether `text` defines `mcp_servers` otherwise than as `[mcp_servers.x]`
/// tables (an inline table or dotted keys at the top level), which a new
/// table would conflict with.
pub fn inline_servers(text: &str) -> bool {
    let kinds = classify(text);
    let mut top = true;
    for (line, kind) in text.split('\n').zip(&kinds) {
        match kind {
            Line::Header(parts) => {
                top = false;
                if parts.len() == 1 && parts[0] == "mcp_servers" {
                    return true;
                }
            }
            Line::Content
                if top
                    && key(line.trim_start()).is_some_and(|(name, rest)| {
                        name == "mcp_servers" && rest.trim_start().starts_with(['=', '.'])
                    }) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// A TOML basic string holding `value`.
fn quoted(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A table key: bare when it can be.
fn table_key(name: &str) -> String {
    if !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        name.to_string()
    } else {
        quoted(name)
    }
}

/// The marked table Graphicle writes for an entry.
pub fn block(name: &str, command: &str, args: &[String]) -> String {
    let args: Vec<String> = args.iter().map(|arg| quoted(arg)).collect();
    format!(
        "{START}\n[mcp_servers.{}]\ncommand = {}\nargs = [{}]\n{END}\n",
        table_key(name),
        quoted(command),
        args.join(", ")
    )
}

/// `text` with the marked table for `name` added at its end, after a blank
/// line.
pub fn append(text: &str, name: &str, command: &str, args: &[String]) -> String {
    let mut out = text.to_string();
    if !out.is_empty() {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push('\n');
    }
    out.push_str(&block(name, command, args));
    out
}

/// `text` without the table `name` (its subtables and Graphicle's marker
/// lines around it included), the removed lines and the line they started
/// at, so that [`reinsert`] puts them back exactly; `None` when there is no
/// such table.
pub fn remove(text: &str, name: &str) -> Option<(String, String, usize)> {
    let table = tables(text).into_iter().find(|table| table.name == name)?;
    let mut lines: Vec<&str> = text.split('\n').collect();
    let mut start = table.start;
    let mut end = table.end;
    if start > 0
        && lines[start - 1]
            .trim_start()
            .starts_with("# graphicle-start")
    {
        start -= 1;
    }
    if end < lines.len() && lines[end].trim() == END {
        end += 1;
    }
    // The blank line before the table goes with it when, without the
    // table, it would double another blank line or end the file.
    if start > 0
        && lines[start - 1].trim().is_empty()
        && (end >= lines.len() || lines[end].trim().is_empty())
    {
        start -= 1;
    }
    let removed = lines[start..end].join("\n");
    lines.drain(start..end);
    Some((lines.join("\n"), removed, start))
}

/// `text` with `removed` (lines [`remove`] returned) put back at line `at`,
/// or at the nearest safe top-level table boundary (or before the file's final
/// newline) when the file shifted. Preserves CRLF line endings.
pub fn reinsert(text: &str, removed: &str, at: usize) -> String {
    let (unix_text, crlf) = crate::setup::unix(text);
    let (unix_removed, _) = crate::setup::unix(removed);
    let kinds = classify(&unix_text);
    let mut lines: Vec<&str> = unix_text.split('\n').collect();
    // A file ending in a newline splits into a last empty line, which stays
    // last.
    let last = if lines.len() > 1 && lines.last() == Some(&"") {
        lines.len() - 1
    } else {
        lines.len()
    };
    let mut pos = at.min(last);
    while pos < last && !safe_table_boundary(&kinds, pos, last) {
        pos += 1;
    }
    let adjusted = pos != at.min(last);
    let mut out: Vec<&str> = lines.drain(..pos).collect();
    if adjusted && pos == last && pos > 0 && !out[pos - 1].trim().is_empty() {
        out.push("");
    }
    out.extend(unix_removed.split('\n'));
    out.extend(lines);
    crate::setup::native(out.join("\n"), crlf)
}

fn safe_table_boundary(kinds: &[Line], pos: usize, last: usize) -> bool {
    let prev_header = kinds[..pos].iter().rev().find_map(|line| match line {
        Line::Header(parts) => Some(parts.as_slice()),
        _ => None,
    });
    let next = (pos..last).find(|&i| !matches!(kinds[i], Line::Blank));
    match next {
        None => {
            // EOF (after any trailing blanks/comments): safe as long as we are
            // not inside an unclosed multi-line continuation.
            !matches!(kinds.get(pos), Some(Line::Continuation))
                && (pos == 0 || !matches!(kinds[pos - 1], Line::Continuation))
        }
        Some(idx) => match &kinds[idx] {
            Line::Header(parts) => {
                // Never insert between a table and its own subtable (e.g. [mcp_servers.a] and [mcp_servers.a.env]).
                if let Some(prev) = prev_header {
                    let same_parent = (parts.len() > prev.len() && parts[..prev.len()] == *prev)
                        || (prev.len() >= 2 && parts.len() > 2 && parts[..2] == prev[..2]);
                    if same_parent {
                        return false;
                    }
                }
                true
            }
            Line::Content | Line::Continuation | Line::Blank => false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"model = "o4"

# The docs server.
[mcp_servers.docs]
command = "npx"
args = [
  "-y", # the package
  "docs-mcp",
]

[mcp_servers.docs.env]
TOKEN_NAME = "DOCS"

[profiles.fast]
model = "o4-mini"
"#;

    #[test]
    fn tables_follow_multi_line_values_and_subtables() {
        let found = tables(CONFIG);
        assert_eq!(found.len(), 1);
        let docs = &found[0];
        assert_eq!(docs.name, "docs");
        assert_eq!(docs.command.as_deref(), Some("npx"));
        assert_eq!(
            docs.args.as_deref(),
            Some(&["-y".to_string(), "docs-mcp".to_string()][..])
        );
        let lines: Vec<&str> = CONFIG.split('\n').collect();
        assert_eq!(lines[docs.start], "[mcp_servers.docs]");
        assert_eq!(lines[docs.end - 1], "TOKEN_NAME = \"DOCS\"");
        assert!(!inline_servers(CONFIG));
        assert!(inline_servers(
            "mcp_servers = { a = { command = \"x\" } }\n"
        ));
        assert!(inline_servers("[mcp_servers]\nx.command = \"y\"\n"));
    }

    #[test]
    fn a_written_table_reads_back_and_its_removal_restores_the_file() {
        let args: Vec<String> = [
            "--data-dir",
            "/home/a b/data \"x\"",
            "mcp",
            "--project",
            "p1",
        ]
        .map(String::from)
        .to_vec();
        let written = append(CONFIG, "graphicle-app", "/opt/bin/graphicle", &args);
        let table = tables(&written)
            .into_iter()
            .find(|table| table.name == "graphicle-app")
            .unwrap();
        assert_eq!(table.command.as_deref(), Some("/opt/bin/graphicle"));
        assert_eq!(table.args.as_deref(), Some(&args[..]));
        let (back, removed, at) = remove(&written, "graphicle-app").unwrap();
        assert_eq!(back, CONFIG);
        assert!(
            removed.contains(START) && removed.ends_with(END),
            "{removed}"
        );
        assert_eq!(reinsert(&back, &removed, at), written);
        // Codex's own format (`codex mcp add`), without markers.
        let codex =
            format!("{CONFIG}\n[mcp_servers.graphicle-app]\ncommand = \"g\"\nargs = [\"mcp\"]\n");
        let (back, _, _) = remove(&codex, "graphicle-app").unwrap();
        assert_eq!(back, CONFIG);
        assert!(remove(CONFIG, "graphicle-app").is_none());
    }

    #[test]
    fn tables_read_past_multi_line_strings_with_non_ascii_text() {
        let text = "developer_instructions = \"\"\"\nAnswer in fran\u{e7}ais \u{2014} briefly.\n\"\"\"\nnotes = '''caf\u{e9}'''\n\n[mcp_servers.docs]\ncommand = \"npx\"\nargs = [\"docs-mcp\"]\n";
        let found = tables(text);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "docs");
        assert_eq!(found[0].command.as_deref(), Some("npx"));
        assert!(!inline_servers(text));
    }

    #[test]
    fn removing_a_table_keeps_the_comments_of_the_next() {
        let text = "[mcp_servers.graphify]\ncommand = \"graphify\"\nargs = [\"--mcp\"]\n\n# Mine.\n[mcp_servers.mine]\ncommand = \"m\"\n";
        let (back, removed, at) = remove(text, "graphify").unwrap();
        assert_eq!(back, "\n# Mine.\n[mcp_servers.mine]\ncommand = \"m\"\n");
        assert_eq!(reinsert(&back, &removed, at), text);
    }

    #[test]
    fn quoted_table_headers_with_brackets_round_trip() {
        let args = vec!["mcp".to_string()];
        let written = append(CONFIG, "app[1]", "/opt/bin/graphicle", &args);
        let found = tables(&written);
        let entry = found
            .iter()
            .find(|table| table.name == "app[1]")
            .expect("quoted header containing ']' must be parsed");
        assert_eq!(entry.command.as_deref(), Some("/opt/bin/graphicle"));
        assert_eq!(entry.args.as_deref(), Some(&args[..]));
        let (back, removed, at) = remove(&written, "app[1]").unwrap();
        assert_eq!(back, CONFIG);
        assert_eq!(reinsert(&back, &removed, at), written);

        let with_subtable = r#"[mcp_servers."app[1]"]
command = "npx"
args = ["docs-mcp"]

[mcp_servers."app[1]".env]
KEY = "val"

[[profiles."a]]b"]]
model = "o4"
"#;
        let found = tables(with_subtable);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "app[1]");
        let (back, removed, at) = remove(with_subtable, "app[1]").unwrap();
        assert_eq!(back, "\n[[profiles.\"a]]b\"]]\nmodel = \"o4\"\n");
        assert_eq!(reinsert(&back, &removed, at), with_subtable);

        assert_eq!(
            header("[mcp_servers.'a.b]c'] # ok"),
            Some(vec!["mcp_servers".to_string(), "a.b]c".to_string()])
        );
        assert_eq!(header(r#"[mcp_servers."bad]"#), None);
        assert_eq!(header("[mcp_servers.docs]]"), None);
        assert_eq!(header("[[mcp_servers.docs]"), None);
    }

    #[test]
    fn multiline_strings_and_dotted_keys_do_not_spoof_servers_or_fields() {
        let text = r#"developer_instructions = """
mcp_servers = { fake = { command = "x" } }
mcp_servers are configured per project
"""

[mcp_servers.docs]
command = "npx"
args = [
  "-y",

  # comment inside multi-line array
  "docs-mcp",
]
notes = """
command = "from-multiline"
args = ["from-multiline"]
"""
command.extra = "wrong"
args.extra = ["wrong"]
"a=b" = "ignored"
"#;
        assert!(!inline_servers(text));
        assert!(inline_servers("mcp_servers.a.command = \"x\"\n"));
        let found = tables(text);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "docs");
        assert_eq!(found[0].command.as_deref(), Some("npx"));
        assert_eq!(
            found[0].args.as_deref(),
            Some(&["-y".to_string(), "docs-mcp".to_string()][..])
        );
    }

    #[test]
    fn multiline_strings_ending_with_quotes_keep_later_tables_visible() {
        let text = concat!(
            "notes = [\"\"\"say \"hi\"\"\"\"]\n",
            "raw = ['''say 'hi'''']\n",
            "empty = [\"\"\"\"\"\"]\n",
            "two = [\"\"\"two quotes\"\"\"\"\"]\n\n",
            "[mcp_servers.docs]\n",
            "command = \"npx\"\n",
            "args = [\"docs-mcp\"]\n",
        );
        assert!(!inline_servers(text));
        let found = tables(text);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "docs");
        assert_eq!(found[0].command.as_deref(), Some("npx"));
        assert_eq!(
            found[0].args.as_deref(),
            Some(&["docs-mcp".to_string()][..])
        );
    }
}
