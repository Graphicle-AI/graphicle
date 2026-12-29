//! Graphify Tree-sitter extraction adaptation (Apache-2.0 and retained MIT
//! portions). Limited to explicit source-located declarations/imports/calls;
//! unknown receiver types and ambiguous targets are never silently merged.
use crate::Result;
use regex::Regex;
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::path::{Component, Path};
use std::sync::OnceLock;
use tree_sitter::{Language, Node, Parser};

/// The revision stored with every parse a repository sync caches
/// (`repo_parses`): a new value re-parses cached files once. Bump it whenever
/// the analysis output changes. 8: Rust glob `use` strips `::*` and Rust
/// imports inside inline `mod` blocks record `mod_path`. 9: the import of a long
/// grouped `use` is kept.
pub const REVISION: &str = "graphicle-static-rust-9";

/// Per-file analysis limits. No limit fails an analysis: a
/// file past one is analysed as far as the limit allows, its analysis is
/// `complete: false` with an issue that names the limit, and `limited` says
/// which limit it reached (`"size"`, `"nodes"`, `"calls"` or `"symbols"`).
/// The application passes its operator's settings; [`Limits::default`] are
/// Graphicle Core's defaults. Analyses within the limits are unchanged, so
/// [`REVISION`] stays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Content bytes of a file that is analysed at all; a larger file gets a
    /// text-only analysis (`"size"`).
    pub bytes: usize,
    /// Calls collected per file (`"calls"`).
    pub calls: usize,
    /// Declarations collected per file, and with the bundled parsers imports
    /// and document links (each list) (`"symbols"`).
    pub symbols: usize,
    /// Syntax nodes walked per file (`"nodes"`).
    pub nodes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            bytes: 4 * 1024 * 1024,
            calls: 50_000,
            symbols: 16_000,
            nodes: 2_000_000,
        }
    }
}

/// The longest source path analysed, in bytes; a longer one gets the
/// text-only analysis.
pub const MAX_PATH_BYTES: usize = 2000;

/// Most analyses [`graph`] relates in one call. The application's project
/// limit applies first; past this a project's file relationships come from
/// its projected code graph only.
pub const GRAPH_FILE_LIMIT: usize = 5000;

/// The revision a cache records for an analysis that is not complete within
/// `limits` (one with `limited` or `skipped`): such an analysis is redone
/// once when the limits change, while complete analyses keep [`REVISION`].
pub fn limited_revision(limits: &Limits) -> String {
    format!(
        "{REVISION}+limits-{}-{}-{}-{}",
        limits.bytes, limits.calls, limits.symbols, limits.nodes
    )
}

/// The issue of a file whose declarations nest deeper, or have longer names,
/// than [`too_nested`] allows.
const NESTING_ISSUE: &str = "Declaration nesting limit reached";
/// Longest single identifier name tracked in `symbols`, `scope`, or `shadowed_bindings`.
const MAX_IDENT_BYTES: usize = 512;
/// The longest qualified name whose declaration is entered, in bytes. Every
/// symbol and call below it repeats the name.
const MAX_SCOPE_BYTES: usize = 4096;
/// Maximum AST nesting depth walked inside `pattern_names` / `assignment_names`.
const MAX_PATTERN_DEPTH: usize = 32_768;
/// Maximum AST nodes visited in one `pattern_names` call.
const MAX_PATTERN_NODES: usize = 65_536;

/// The issues of `analysis` that its [`Limits`] caused (none for an
/// analysis within them).
pub fn limit_issues(analysis: &Value) -> Vec<&str> {
    analysis["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|issue| {
            issue.starts_with("Too large to analyse")
                || issue.starts_with("Path too long to analyse")
                || issue.starts_with("Analysis stopped at ")
                || issue.contains(" list truncated at ")
        })
        .collect()
}

/// `12345678` as `12,345,678`.
fn grouped(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `n` things: `1 call`, `50,000 calls`.
fn counted(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{} {many}", grouped(n))
    }
}

/// The analysis of a file that is not parsed: no symbols, imports, calls or
/// links; its text is still indexed and searchable.
fn text_only(issue: String, limited: Option<&str>, skipped: Option<&str>) -> Value {
    let mut analysis = json!({"revision":REVISION,"symbols":[],"imports":[],"calls":[],"links":[],"shadowed_bindings":[],
        "parser":"text","complete":false,"issues":[issue]});
    if let Some(limited) = limited {
        analysis["limited"] = json!(limited);
    }
    if let Some(reason) = skipped {
        analysis["skipped"] = json!(reason);
    }
    analysis
}

/// The analysis recorded for a file whose analysis failed (`reason`): the
/// file is skipped by structure analysis and searchable as text only.
pub fn skipped(reason: &str) -> Value {
    text_only(
        format!("Not analysed: {reason}; searchable as text only"),
        None,
        Some(reason),
    )
}

fn value<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    std::str::from_utf8(&source[node.byte_range()]).unwrap_or("")
}
fn field<'a>(node: Node<'_>, name: &str, source: &'a [u8]) -> &'a str {
    node.child_by_field_name(name)
        .map(|n| value(n, source))
        .unwrap_or("")
}

/// The names a pattern binds. The pattern's nodes wait in a list, not on the
/// thread's stack: a pattern nests as deep as its file wants. Each node read
/// takes one from `budget`, which bounds functions nested in the default
/// values of each other's parameters; at none left (or past the per-pattern
/// depth/node cap) the rest is not read and `true` is returned.
fn pattern_names(
    root: Node<'_>,
    source: &[u8],
    out: &mut BTreeSet<String>,
    max_names: usize,
    budget: &mut usize,
) -> bool {
    if max_names == 0 {
        return false;
    }
    let mut stack = vec![(root, 0usize)];
    let mut visited = 0usize;
    let mut nesting_limited = false;
    while let Some((node, depth)) = stack.pop() {
        if *budget == 0 {
            nesting_limited = true;
            break;
        }
        *budget -= 1;
        visited += 1;
        if visited > MAX_PATTERN_NODES || depth > MAX_PATTERN_DEPTH {
            nesting_limited = true;
            break;
        }
        let kind = node.kind();
        if matches!(kind, "identifier" | "shorthand_property_identifier_pattern") {
            let text = value(node, source);
            if !text.is_empty() && text.len() <= MAX_IDENT_BYTES {
                if out.len() >= max_names && !out.contains(text) {
                    break;
                }
                out.insert(text.to_string());
            }
            continue;
        }
        if matches!(
            kind,
            "attribute"
                | "member_expression"
                | "type_annotation"
                | "type_identifier"
                | "generic_type"
        ) {
            continue;
        }
        if let Some(pattern) = ["name", "pattern", "left"]
            .into_iter()
            .find_map(|name| node.child_by_field_name(name))
        {
            stack.push((pattern, depth + 1));
            continue;
        }
        if matches!(kind, "typed_parameter" | "typed_default_parameter") {
            if let Some(pattern) = node.named_child(0) {
                stack.push((pattern, depth + 1));
            }
            continue;
        }
        let mut cursor = node.walk();
        let children: Vec<_> = node.named_children(&mut cursor).collect();
        for child in children.into_iter().rev() {
            stack.push((child, depth + 1));
        }
    }
    nesting_limited
}

fn direct_token(node: Node<'_>, token: &str) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .any(|child| child.kind() == token)
}

// A reassigned module attribute is no longer an unambiguous imported callable.
// Conservatively withhold bindings in that lexical scope; do not infer data flow.
fn assignment_names(
    mut node: Node<'_>,
    source: &[u8],
    out: &mut BTreeSet<String>,
    max_names: usize,
    budget: &mut usize,
) -> bool {
    let mut depth = 0usize;
    while matches!(
        node.kind(),
        "attribute" | "member_expression" | "subscript" | "subscript_expression"
    ) {
        depth += 1;
        if depth > MAX_PATTERN_DEPTH {
            return true;
        }
        let Some(object) = node
            .child_by_field_name("object")
            .or_else(|| node.child_by_field_name("value"))
        else {
            return false;
        };
        node = object;
    }
    pattern_names(node, source, out, max_names, budget)
}

pub fn expanded_language(path: &str) -> Option<&'static str> {
    let name = Path::new(path).file_name()?.to_str()?;
    if name == "Dockerfile" {
        return Some("dockerfile");
    }
    if name == "Makefile" {
        return Some("make");
    }
    let ext = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "go" => "go",
        "java" => "java",
        "astro" => "astro",
        "razor" | "cshtml" => "razor",
        "robot" => "robot",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "cu" | "cuh" | "metal" => "cpp",
        "rb" | "rake" => "ruby",
        "cs" => "csharp",
        "kt" | "kts" => "kotlin",
        "scala" => "scala",
        "php" => "php",
        "swift" => "swift",
        "lua" | "luau" => "lua",
        "zig" => "zig",
        "ps1" | "psm1" | "psd1" => "powershell",
        "ex" | "exs" => "elixir",
        "m" | "mm" => "objc",
        "jl" => "julia",
        "f" | "f90" | "f95" | "f03" | "f08" => "fortran",
        "vue" => "vue",
        "svelte" => "svelte",
        "dart" => "dart",
        "ml" | "mli" => "ocaml",
        "lisp" | "cl" | "lsp" | "asd" => "commonlisp",
        "v" | "sv" | "svh" => "verilog",
        "sql" => "sql",
        "pas" | "pp" | "dpr" | "dpk" | "lpr" | "inc" => "pascal",
        "sh" | "bash" => "bash",
        "json" => "json",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "tf" | "tfvars" | "hcl" => "hcl",
        "cls" | "trigger" => "apex",
        "xml" | "csproj" | "fsproj" | "vbproj" | "slnx" | "xaml" | "lpk" => "xml",
        "html" | "htm" => "html",
        "css" => "css",
        "r" => "r",
        "hs" => "haskell",
        "cmake" => "cmake",
        _ => return None,
    })
}

/// The time a parse of `content` may take: two seconds, plus a millisecond
/// per kilobyte.
fn parse_budget_ms(content: &str) -> u64 {
    2000 + content.len() as u64 / 1000
}

struct PendingCall {
    callee: String,
    line: usize,
    byte_start: u64,
    byte_end: u64,
}

/// For each call, the index of the narrowest symbol span `(byte_start, byte_end)`
/// enclosing it (first index on ties), in `O((S + C) log S)` via sweep-line.
fn assign_callers(spans: &[(u64, u64)], pending: &[PendingCall]) -> Vec<Option<usize>> {
    let mut callers = vec![None; pending.len()];
    if spans.is_empty() || pending.is_empty() {
        return callers;
    }
    let mut span_order: Vec<usize> = (0..spans.len()).collect();
    span_order.sort_by_key(|&idx| (spans[idx].0, spans[idx].1, idx));
    let mut call_order: Vec<usize> = (0..pending.len()).collect();
    call_order.sort_by_key(|&idx| (pending[idx].byte_start, pending[idx].byte_end, idx));

    let mut active: BTreeSet<(u64, usize)> = BTreeSet::new();
    let mut end_heap: BinaryHeap<Reverse<(u64, u64, usize)>> = BinaryHeap::new();
    let mut span_pos = 0usize;

    for call_idx in call_order {
        let call = &pending[call_idx];
        let start = call.byte_start;
        let end = call.byte_end;
        if start > end {
            continue;
        }
        while span_pos < span_order.len() {
            let idx = span_order[span_pos];
            let (from, to) = spans[idx];
            if from > start {
                break;
            }
            span_pos += 1;
            if to >= start {
                let width = to - from;
                active.insert((width, idx));
                end_heap.push(Reverse((to, width, idx)));
            }
        }
        while let Some(&Reverse((to, width, idx))) = end_heap.peek() {
            if to >= start {
                break;
            }
            end_heap.pop();
            active.remove(&(width, idx));
        }
        callers[call_idx] = active
            .iter()
            .find(|&&(_, idx)| spans[idx].1 >= end)
            .map(|&(_, idx)| idx);
    }
    callers
}

/// The `limited` kind of an analysis: the most severe limit it reached.
fn limited_kind(nodes: bool, calls: bool, symbols: bool) -> Option<&'static str> {
    if nodes {
        Some("nodes")
    } else if calls {
        Some("calls")
    } else if symbols {
        Some("symbols")
    } else {
        None
    }
}

/// The most Kotlin strings, each in a template of the one before, of a file
/// that is parsed: the grammar pack's scanner ends the process at 512.
const MAX_OPEN_STRINGS: usize = 200;

/// How many strings of a Kotlin source are open at once, at most.
fn open_kotlin_strings(source: &[u8]) -> usize {
    enum Open {
        /// Code, at the top or in `${..}`, with its open braces.
        Code(usize),
        /// A string, in one or in three quotes.
        Text(bool),
    }
    let find = |from: usize, what: &[u8]| {
        source[from.min(source.len())..]
            .windows(what.len())
            .position(|bytes| bytes == what)
            .map_or(source.len(), |at| from + at + what.len())
    };
    let mut open = vec![Open::Code(0)];
    let (mut strings, mut most, mut at) = (0usize, 0usize, 0);
    while at < source.len() {
        let rest = &source[at..];
        let depth = open.len();
        match open.last_mut() {
            Some(Open::Text(triple)) => {
                if rest.starts_with(b"${") {
                    open.push(Open::Code(0));
                    at += 2;
                } else if !*triple && rest[0] == b'\\' {
                    at += 2;
                } else if rest.starts_with(if *triple { b"\"\"\"" } else { b"\"" })
                    || !*triple && rest[0] == b'\n'
                {
                    at += if *triple { 3 } else { 1 };
                    open.pop();
                    strings -= 1;
                } else {
                    at += 1;
                }
            }
            Some(Open::Code(braces)) => match rest[0] {
                b'"' => {
                    let triple = rest.starts_with(b"\"\"\"");
                    at += if triple { 3 } else { 1 };
                    open.push(Open::Text(triple));
                    strings += 1;
                    most = most.max(strings);
                }
                b'\'' if rest.get(1) == Some(&b'\\') => at = find(at + 3, b"'"),
                b'\'' if rest.get(2) == Some(&b'\'') => at += 3,
                b'/' if rest.starts_with(b"//") => at = find(at, b"\n"),
                b'/' if rest.starts_with(b"/*") => at = find(at + 2, b"*/"),
                b'{' => {
                    *braces += 1;
                    at += 1;
                }
                b'}' if *braces == 0 && depth > 1 => {
                    open.pop();
                    at += 1;
                }
                b'}' => {
                    *braces = braces.saturating_sub(1);
                    at += 1;
                }
                _ => at += 1,
            },
            None => return most,
        }
    }
    most
}

/// How deep a scanner may recurse on the caller's stack, which may be a
/// worker thread's 2 MiB; deeper ones run on a parse thread's.
const SCANNER_DEPTH_HERE: usize = 1000;

fn expanded(_path: &str, content: &str, language: &str, limits: &Limits) -> Result<Value> {
    use tree_sitter_language_pack::{ProcessConfig, StructureItem};
    let mut config = ProcessConfig::new(language);
    config.symbols = true;
    config.diagnostics = true;
    config.max_source_bytes = Some(limits.bytes);
    config.parse_timeout_ms = Some(parse_budget_ms(content));
    let processed = tree_sitter_language_pack::process(content, &config)
        .map_err(|e| format!("Source analysis failed: {e}"))?;
    enum StructFrame<'a> {
        Enter(&'a StructureItem),
        Exit,
    }
    let mut symbols = Vec::new();
    let mut symbols_truncated = false;
    let mut nesting_stopped = false;
    let mut scope: Vec<&str> = Vec::new();
    let mut scope_bytes = 0usize;
    let mut stack: Vec<StructFrame<'_>> = processed
        .structure
        .iter()
        .rev()
        .map(StructFrame::Enter)
        .collect();
    while let Some(frame) = stack.pop() {
        match frame {
            StructFrame::Exit => {
                if let Some(popped) = scope.pop() {
                    scope_bytes = scope_bytes.saturating_sub(popped.len());
                }
            }
            StructFrame::Enter(item) => {
                let local = item.name.as_deref().unwrap_or("");
                let mut pushed = false;
                if !local.is_empty() {
                    if local.len() > MAX_IDENT_BYTES
                        || scope.len() >= 100
                        || scope_bytes + local.len() > MAX_SCOPE_BYTES
                    {
                        nesting_stopped = true;
                        continue;
                    }
                    scope.push(local);
                    scope_bytes += local.len();
                    pushed = true;
                    if symbols.len() >= limits.symbols {
                        symbols_truncated = true;
                        break;
                    }
                    let name = scope.join(".");
                    symbols.push(json!({"name":name,"kind":format!("{:?}",item.kind).to_lowercase(),"line":item.span.start_line+1,"end_line":item.span.end_line+1,"byte_start":item.span.start_byte,"byte_end":item.span.end_byte,"signature":item.signature,"basis":"syntax"}));
                }
                if pushed {
                    stack.push(StructFrame::Exit);
                }
                for child in item.children.iter().rev() {
                    stack.push(StructFrame::Enter(child));
                }
            }
        }
    }
    let mut imports = Vec::new();
    let mut imports_full = false;
    for i in &processed.imports {
        push_within(
            &mut imports,
            limits.symbols,
            &mut imports_full,
            json!({"module":i.source,"names":i.items,"alias":i.alias,"line":i.span.start_line+1,"level":0,"wildcard":i.is_wildcard}),
        );
    }
    let spans: Vec<(u64, u64)> = symbols
        .iter()
        .map(|s| {
            (
                s["byte_start"].as_u64().unwrap_or(u64::MAX),
                s["byte_end"].as_u64().unwrap_or(0),
            )
        })
        .collect();
    let mut parser = Parser::new();
    parser
        .set_language(
            &tree_sitter_language_pack::get_language(language).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
    let tree =
        graphicle::extractors::base::parse(&mut parser, content).ok_or("Source parse failed")?;
    let mut nodes = vec![tree.root_node()];
    let mut pending_calls = Vec::new();
    let mut visited = 0;
    let mut nodes_stopped = false;
    let mut calls_truncated = false;
    while let Some(node) = nodes.pop() {
        visited += 1;
        if visited > limits.nodes {
            nodes_stopped = true;
            break;
        }
        if [
            "call",
            "call_expression",
            "method_invocation",
            "method_call_expression",
            "function_call_expression",
            "invocation_expression",
        ]
        .contains(&node.kind())
        {
            let function = node
                .child_by_field_name("function")
                .or_else(|| node.child_by_field_name("name"))
                .or_else(|| node.child_by_field_name("method"));
            if let Some(function) = function
                && function.byte_range().len() <= 500
            {
                let callee = value(function, content.as_bytes());
                if pending_calls.len() >= limits.calls {
                    // Nothing else is collected from the walk.
                    calls_truncated = true;
                    break;
                }
                pending_calls.push(PendingCall {
                    callee: callee.to_owned(),
                    line: node.start_position().row + 1,
                    byte_start: node.start_byte() as u64,
                    byte_end: node.end_byte() as u64,
                });
            }
        }
        let mut cursor = node.walk();
        nodes.extend(node.named_children(&mut cursor));
    }
    let caller_indices = assign_callers(&spans, &pending_calls);
    let calls: Vec<Value> = pending_calls
        .into_iter()
        .zip(caller_indices)
        .map(|(call, caller_idx)| {
            let caller = caller_idx
                .and_then(|index| symbols[index]["name"].as_str())
                .unwrap_or("");
            json!({
                "callee": call.callee,
                "caller": caller,
                "line": call.line,
                "byte_start": call.byte_start,
                "byte_end": call.byte_end,
                "basis": "syntactic_call"
            })
        })
        .collect();
    let mut issues = vec!["Compiler type and overload resolution are not performed".to_string()];
    if processed.metrics.error_count > 0 {
        issues.push("Source contains syntax errors".into());
    }
    if nesting_stopped {
        issues.push(NESTING_ISSUE.into());
    }
    if symbols_truncated {
        issues.push(format!(
            "Declaration list truncated at {}",
            counted(limits.symbols, "declaration", "declarations")
        ));
    }
    if imports_full {
        issues.push(format!(
            "Import list truncated at {}",
            counted(limits.symbols, "import", "imports")
        ));
    }
    if calls_truncated {
        issues.push(format!(
            "Call list truncated at {}",
            counted(limits.calls, "call", "calls")
        ));
    }
    if nodes_stopped {
        issues.push(format!(
            "Analysis stopped at {}",
            counted(limits.nodes, "syntax node", "syntax nodes")
        ));
    }
    let mut result = json!({"revision":REVISION,"symbols":symbols,"imports":imports,"calls":calls,"links":[],"parser":"tree-sitter-language-pack","language":language,"complete":false,"issues":issues,"metrics":processed.metrics,"capabilities":{"syntax":true,"compiler_resolution":false}});
    if let Some(kind) = limited_kind(
        nodes_stopped,
        calls_truncated,
        symbols_truncated || imports_full,
    ) {
        result["limited"] = json!(kind);
    }
    Ok(result)
}

/// [`analyze_with`] Graphicle Core's default [`Limits`].
pub fn analyze(path: &str, content: &str) -> Result<Value> {
    analyze_with(path, content, &Limits::default())
}

/// The structure of one source file within `limits`. Limits never fail it
/// (see [`Limits`]); an error means the file could not be analysed at all.
pub fn analyze_with(path: &str, content: &str, limits: &Limits) -> Result<Value> {
    if path.len() > MAX_PATH_BYTES {
        return Ok(text_only(
            format!(
                "Path too long to analyse ({} bytes; limit {}); searchable as text only",
                grouped(path.len()),
                grouped(MAX_PATH_BYTES)
            ),
            Some("size"),
            None,
        ));
    }
    if content.len() > limits.bytes {
        return Ok(text_only(
            format!(
                "Too large to analyse ({} bytes; limit {}); searchable as text only",
                grouped(content.len()),
                grouped(limits.bytes)
            ),
            Some("size"),
            None,
        ));
    }
    let ext = Path::new(path)
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("");
    let legacy = match ext {
        "py" => Some("python"),
        "js" | "jsx" | "mjs" | "cjs" => Some("javascript"),
        "ts" | "mts" | "cts" => Some("typescript"),
        "tsx" => Some("tsx"),
        "rs" => Some("rust"),
        _ => None,
    };
    if legacy.is_none()
        && let Some(language) = expanded_language(path)
    {
        use graphicle::extractors::base::{MAX_SCANNER_DEPTH, scanner_depth};
        if language == "kotlin" && open_kotlin_strings(content.as_bytes()) > MAX_OPEN_STRINGS {
            return Ok(skipped(&format!(
                "more than {MAX_OPEN_STRINGS} strings open in one another"
            )));
        }
        // The scanners of these grammars recurse once per level.
        let levels = scanner_depth(language, content.as_bytes());
        if levels > MAX_SCANNER_DEPTH {
            return Ok(skipped(&format!(
                "more than {} nested comments or template strings",
                grouped(MAX_SCANNER_DEPTH)
            )));
        }
        let mut result = if levels > SCANNER_DEPTH_HERE {
            graphicle::par::try_with_parse_stack(|| expanded(path, content, language, limits))
                .map_err(|e| format!("Source analysis failed: {e}"))??
        } else {
            expanded(path, content, language, limits)?
        };
        if language == "json"
            && let Some(config) = crate::bindings::configuration(content)
            && (config.get("compilerOptions").is_some() || config.get("extends").is_some())
        {
            result["module_configuration"] = config;
        }
        return Ok(result);
    }
    let language: Option<Language> = legacy
        .map(tree_sitter_language_pack::get_language)
        .transpose()
        .map_err(|e| format!("Bundled parser unavailable: {e}"))?;
    let mut symbols = Vec::new();
    let mut imports = Vec::new();
    let mut calls = Vec::new();
    let mut links = Vec::new();
    let mut issues = Vec::new();
    let mut shadowed = Vec::new();
    let (mut symbols_full, mut imports_full, mut links_full, mut shadowed_full) =
        (false, false, false, false);
    let (mut nodes_stopped, mut calls_truncated, mut pattern_limited) = (false, false, false);
    let parser_name = if language.is_some() {
        "tree-sitter-rust"
    } else {
        "text"
    };
    if let Some(language) = language {
        let mut parser = Parser::new();
        parser
            .set_language(&language)
            .map_err(|_| "Parser grammar is incompatible")?;
        let tree = graphicle::extractors::base::parse(&mut parser, content)
            .ok_or("Source parsing did not complete")?;
        if tree.root_node().has_error() {
            issues.push(
                "Source has syntax errors; extracted relationships may be incomplete".to_owned(),
            );
        }
        enum WalkFrame<'a> {
            Enter(Node<'a>),
            ExitScope,
            ExitModPath,
        }
        let raw = content.as_bytes();
        let mut stack = vec![WalkFrame::Enter(tree.root_node())];
        let mut scope: Vec<String> = Vec::new();
        let mut scope_bytes = 0usize;
        let mut mod_path: Vec<String> = Vec::new();
        let mut mod_path_bytes = 0usize;
        let mut visited = 0;
        let mut pattern_nodes = limits.nodes / 4;
        while let Some(frame) = stack.pop() {
            let node = match frame {
                WalkFrame::ExitScope => {
                    if let Some(popped) = scope.pop() {
                        scope_bytes = scope_bytes.saturating_sub(popped.len());
                    }
                    continue;
                }
                WalkFrame::ExitModPath => {
                    if let Some(popped) = mod_path.pop() {
                        mod_path_bytes = mod_path_bytes.saturating_sub(popped.len());
                    }
                    continue;
                }
                WalkFrame::Enter(node) => node,
            };
            visited += 1;
            if visited > limits.nodes {
                nodes_stopped = true;
                break;
            }
            let kind = node.kind();
            let line = node.start_position().row + 1;
            let parent_scope_len = scope.len();
            let parent_mod_len = mod_path.len();
            let mut did_push_scope = false;
            let mut did_push_mod = false;
            let mut scope_overflow = false;
            if ext == "rs" && kind == "mod_item" && node.child_by_field_name("body").is_some() {
                let name = field(node, "name", raw);
                if !name.is_empty() && name.len() <= MAX_IDENT_BYTES {
                    if mod_path_bytes + name.len() <= MAX_SCOPE_BYTES {
                        mod_path_bytes += name.len();
                        mod_path.push(name.to_owned());
                        did_push_mod = true;
                    } else {
                        scope_overflow = true;
                    }
                }
            }
            let definition = match kind {
                "function_definition"
                | "function_declaration"
                | "function_item"
                | "method_definition"
                | "function_signature" => Some("function"),
                "class_definition" | "class_declaration" => Some("class"),
                "struct_item" => Some("struct"),
                "trait_item" => Some("trait"),
                "enum_item" | "enum_declaration" => Some("enum"),
                "interface_declaration" => Some("interface"),
                "type_alias_declaration" | "type_item" => Some("type"),
                _ => None,
            };
            if let Some(definition) = definition {
                let name = field(node, "name", raw);
                if !name.is_empty() && name.len() <= MAX_IDENT_BYTES {
                    if scope_bytes + name.len() <= MAX_SCOPE_BYTES {
                        scope_bytes += name.len();
                        scope.push(name.to_owned());
                        did_push_scope = true;
                        push_within(
                            &mut symbols,
                            limits.symbols,
                            &mut symbols_full,
                            json!({"name":scope.join("."),"kind":definition,
                        "line":line,"end_line":node.end_position().row+1,"byte_start":node.start_byte(),"byte_end":node.end_byte()}),
                        );
                    } else {
                        scope_overflow = true;
                    }
                }
            }
            if kind == "variable_declarator"
                && let Some(v) = node.child_by_field_name("value")
                && matches!(v.kind(), "arrow_function" | "function_expression")
            {
                let name = field(node, "name", raw);
                if !name.is_empty() && name.len() <= MAX_IDENT_BYTES {
                    if scope_bytes + name.len() <= MAX_SCOPE_BYTES {
                        scope_bytes += name.len();
                        scope.push(name.to_owned());
                        did_push_scope = true;
                        push_within(
                            &mut symbols,
                            limits.symbols,
                            &mut symbols_full,
                            json!({"name":scope.join("."),
                                "kind":"function","line":line,"end_line":node.end_position().row+1,"byte_start":node.start_byte(),"byte_end":node.end_byte()}),
                        );
                    } else {
                        scope_overflow = true;
                    }
                }
            }
            if let Some(parameters) = node.child_by_field_name("parameters") {
                let mut names = BTreeSet::new();
                let max_names = limits
                    .symbols
                    .saturating_sub(shadowed.len())
                    .saturating_add(1);
                if pattern_names(parameters, raw, &mut names, max_names, &mut pattern_nodes) {
                    pattern_limited = true;
                }
                if !names.is_empty() {
                    let current_scope = scope.join(".");
                    for name in names {
                        push_within(
                            &mut shadowed,
                            limits.symbols,
                            &mut shadowed_full,
                            json!({"name":name,"scope":current_scope,"kind":"parameter"}),
                        );
                    }
                }
            }
            if matches!(
                kind,
                "assignment"
                    | "assignment_expression"
                    | "augmented_assignment"
                    | "augmented_assignment_expression"
                    | "variable_declarator"
                    | "let_declaration"
                    | "for_statement"
            ) {
                let target = node
                    .child_by_field_name("left")
                    .or_else(|| node.child_by_field_name("name"))
                    .or_else(|| node.child_by_field_name("pattern"));
                let callable = node
                    .child_by_field_name("value")
                    .is_some_and(|v| matches!(v.kind(), "arrow_function" | "function_expression"));
                if !callable && let Some(target) = target {
                    let mut names = BTreeSet::new();
                    let max_names = limits
                        .symbols
                        .saturating_sub(shadowed.len())
                        .saturating_add(1);
                    if assignment_names(target, raw, &mut names, max_names, &mut pattern_nodes) {
                        pattern_limited = true;
                    }
                    if !names.is_empty() {
                        let enclosing_scope = scope[..parent_scope_len].join(".");
                        for name in names {
                            push_within(
                                &mut shadowed,
                                limits.symbols,
                                &mut shadowed_full,
                                json!({"name":name,"scope":enclosing_scope,"kind":"assignment"}),
                            );
                        }
                    }
                }
            }
            if ext == "py" && kind == "import_statement" {
                let enclosing_scope = scope[..parent_scope_len].join(".");
                let mut cursor = node.walk();
                for item in node.named_children(&mut cursor) {
                    let module = if item.kind() == "aliased_import" {
                        field(item, "name", raw)
                    } else {
                        value(item, raw)
                    };
                    if !module.is_empty() && module.len() <= MAX_PATH_BYTES {
                        push_within(
                            &mut imports,
                            limits.symbols,
                            &mut imports_full,
                            json!({"module":module,"level":0,"names":[],"line":line,
                        "alias":field(item,"alias",raw),"scope":enclosing_scope}),
                        );
                    }
                }
            }
            if ext == "py" && kind == "import_from_statement" {
                let module_node = node.child_by_field_name("module_name");
                let original = module_node.map(|n| value(n, raw)).unwrap_or("");
                let level = original.chars().take_while(|x| *x == '.').count();
                let mut names = Vec::new();
                let mut bindings = BTreeMap::new();
                let mut cursor = node.walk();
                for item in node.named_children(&mut cursor) {
                    if Some(item) == module_node {
                        continue;
                    }
                    let name = if item.kind() == "aliased_import" {
                        field(item, "name", raw)
                    } else {
                        value(item, raw)
                    };
                    if name == "*" {
                        issues.push(format!(
                            "Wildcard import at line {line}; symbol resolution is incomplete"
                        ));
                    }
                    if !name.is_empty()
                        && name.len() <= MAX_IDENT_BYTES
                        && names.len() < limits.symbols
                    {
                        names.push(name.to_owned());
                        let alias = field(item, "alias", raw);
                        let bound = if alias.is_empty() { name } else { alias };
                        if bound.len() <= MAX_IDENT_BYTES {
                            bindings.insert(bound.to_owned(), name.to_owned());
                        }
                    }
                }
                push_within(
                    &mut imports,
                    limits.symbols,
                    &mut imports_full,
                    json!({"module":original.trim_start_matches('.'),"level":level,"names":names,"line":line,"bindings":bindings,"scope":scope[..parent_scope_len].join(".")}),
                );
            }
            if matches!(kind, "import_statement" | "export_statement") && ext != "py" {
                let source = field(node, "source", raw);
                if !source.is_empty() && source.len() <= MAX_PATH_BYTES {
                    if source.contains('\\') {
                        issues.push(format!("Escaped module specifier at line {line}"));
                    } else {
                        let mut bindings = BTreeMap::new();
                        let mut namespace = String::new();
                        let type_only = direct_token(node, "type");
                        let mut parts = vec![node];
                        let mut part_visits = 0usize;
                        while let Some(part) = parts.pop() {
                            part_visits += 1;
                            if part_visits > limits.nodes {
                                break;
                            }
                            if matches!(part.kind(), "import_specifier" | "export_specifier") {
                                if type_only || direct_token(part, "type") {
                                    continue;
                                }
                                let name = field(part, "name", raw);
                                let alias = field(part, "alias", raw);
                                if !name.is_empty()
                                    && name.len() <= MAX_IDENT_BYTES
                                    && bindings.len() < limits.symbols
                                {
                                    let bound = if alias.is_empty() { name } else { alias };
                                    if bound.len() <= MAX_IDENT_BYTES {
                                        bindings.insert(bound.to_string(), name.to_string());
                                    }
                                }
                            } else if part.kind() == "namespace_import"
                                && let Some(name) = part.named_child(0)
                            {
                                let ns = value(name, raw);
                                if ns.len() <= MAX_IDENT_BYTES {
                                    namespace = ns.to_string();
                                }
                            }
                            let mut cursor = part.walk();
                            parts.extend(part.named_children(&mut cursor));
                        }
                        push_within(
                            &mut imports,
                            limits.symbols,
                            &mut imports_full,
                            json!({"module":source.trim_matches(['\'','"']),"level":0,"names":[],"line":line,"bindings":bindings,"namespace":namespace,"scope":scope[..parent_scope_len].join("."),"reexport":kind=="export_statement","type_only":type_only}),
                        );
                    }
                }
            }
            if ext == "rs" && matches!(kind, "use_declaration" | "mod_item") {
                if kind == "mod_item" && node.child_by_field_name("body").is_none() {
                    let mut imp = json!({"module":field(node,"name",raw),"level":0,"names":[],"line":line,"namespace":field(node,"name",raw),"scope":scope[..parent_scope_len].join(".")});
                    if parent_mod_len > 0 {
                        imp["mod_path"] = json!(&mod_path[..parent_mod_len]);
                    }
                    push_within(&mut imports, limits.symbols, &mut imports_full, imp);
                }
                if kind == "use_declaration" {
                    let argument = field(node, "argument", raw);
                    if argument.contains('{') || argument.contains('*') {
                        issues.push(format!(
                            "Rust grouped/glob use at line {line}; explicit module navigation only"
                        ));
                    }
                    let module = argument
                        .split("::{")
                        .next()
                        .unwrap_or(argument)
                        .split(" as ")
                        .next()
                        .unwrap_or(argument);
                    let module = module.strip_suffix("::*").unwrap_or(module);
                    if module.len() <= MAX_PATH_BYTES {
                        let mut bindings = BTreeMap::new();
                        if !argument.contains(['{', '*'])
                            && let Some((_, name)) = module.rsplit_once("::")
                        {
                            let local = argument
                                .split_once(" as ")
                                .map(|(_, name)| name)
                                .unwrap_or(name);
                            if local.len() <= MAX_IDENT_BYTES && name.len() <= MAX_IDENT_BYTES {
                                bindings.insert(local.to_string(), name.to_string());
                            }
                        }
                        let mut imp = json!({"module":module,"level":0,"names":[],"line":line,"bindings":bindings,"scope":scope[..parent_scope_len].join(".")});
                        if parent_mod_len > 0 {
                            imp["mod_path"] = json!(&mod_path[..parent_mod_len]);
                        }
                        push_within(&mut imports, limits.symbols, &mut imports_full, imp);
                    } else {
                        issues.push(format!(
                            "Rust use at line {line} names a path over {} bytes and was left out",
                            grouped(MAX_PATH_BYTES)
                        ));
                    }
                }
            }
            if matches!(kind, "call" | "call_expression") {
                // The length first: in a chain of calls each text holds the
                // ones before it.
                let function = node
                    .child_by_field_name("function")
                    .filter(|function| function.byte_range().len() < 500)
                    .map_or("", |function| value(function, raw));
                if !function.is_empty() {
                    if calls.len() < limits.calls {
                        calls.push(json!({"caller":scope[..parent_scope_len].join("."),"callee":function,"line":line,"byte_start":node.start_byte(),"byte_end":node.end_byte(),"basis":"syntactic_call"}));
                    } else {
                        calls_truncated = true;
                    }
                    if matches!(function, "require" | "import") && ext != "py" {
                        let argument = field(node, "arguments", raw);
                        let arg = argument
                            .trim_start_matches('(')
                            .trim_end_matches(')')
                            .trim();
                        if arg.len() > 1
                            && (arg.starts_with('"') || arg.starts_with('\''))
                            && !arg.contains('\\')
                            && !arg.contains(',')
                        {
                            push_within(
                                &mut imports,
                                limits.symbols,
                                &mut imports_full,
                                json!({"module":arg.trim_matches(['\'','"']),"level":0,"names":[],"line":line}),
                            );
                        } else {
                            issues.push(format!("Dynamic module reference at line {line}"));
                        }
                    }
                }
            }
            if pattern_nodes == 0 {
                nodes_stopped = true;
                break;
            }
            if scope.len() > 100 || mod_path.len() > 100 || scope_overflow {
                if did_push_scope && let Some(popped) = scope.pop() {
                    scope_bytes = scope_bytes.saturating_sub(popped.len());
                }
                if did_push_mod && let Some(popped) = mod_path.pop() {
                    mod_path_bytes = mod_path_bytes.saturating_sub(popped.len());
                }
                issues.push(NESTING_ISSUE.into());
                continue;
            }
            if did_push_mod {
                stack.push(WalkFrame::ExitModPath);
            }
            if did_push_scope {
                stack.push(WalkFrame::ExitScope);
            }
            let mut cursor = node.walk();
            let children: Vec<_> = node.named_children(&mut cursor).collect();
            for child in children.into_iter().rev() {
                stack.push(WalkFrame::Enter(child));
            }
        }
    } else if !matches!(
        ext,
        "md" | "mdx"
            | "txt"
            | "rst"
            | "json"
            | "yaml"
            | "yml"
            | "toml"
            | "ini"
            | "cfg"
            | "graphql"
            | "gql"
            | "sql"
            | ""
    ) {
        issues.push(
            "Language is searchable as text; native structural extraction is unavailable".into(),
        );
    }
    if matches!(ext, "md" | "mdx" | "rst") {
        static LINK: OnceLock<Regex> = OnceLock::new();
        let re = LINK.get_or_init(|| Regex::new(r"\[[^\]\n]+\]\(([^\s)]+)\)").unwrap());
        for (number, line) in content.lines().enumerate() {
            if line.starts_with('#') {
                push_within(
                    &mut symbols,
                    limits.symbols,
                    &mut symbols_full,
                    json!({"name":line.trim_start_matches(['#',' ']).chars().take(160).collect::<String>(),"kind":"heading","line":number+1,"end_line":number+1}),
                );
            }
            for m in re.captures_iter(line) {
                push_within(
                    &mut links,
                    limits.symbols,
                    &mut links_full,
                    json!({"module":m[1].to_owned(),"line":number+1}),
                );
            }
        }
    }
    for (full, list, one, many) in [
        (symbols_full, "Declaration", "declaration", "declarations"),
        (imports_full, "Import", "import", "imports"),
        (links_full, "Link", "link", "links"),
        (
            shadowed_full,
            "Shadowed binding",
            "shadowed binding",
            "shadowed bindings",
        ),
    ] {
        if full {
            issues.push(format!(
                "{list} list truncated at {}",
                counted(limits.symbols, one, many)
            ));
        }
    }
    if pattern_limited {
        issues.push("Pattern nesting limit reached".into());
    }
    if calls_truncated {
        issues.push(format!(
            "Call list truncated at {}",
            counted(limits.calls, "call", "calls")
        ));
    }
    if nodes_stopped {
        issues.push(format!(
            "Analysis stopped at {}",
            counted(limits.nodes, "syntax node", "syntax nodes")
        ));
    }
    issues.sort();
    issues.dedup();
    let mut result = json!({"revision":REVISION,"symbols":symbols,"imports":imports,"calls":calls,"links":links,"shadowed_bindings":shadowed,
        "parser":parser_name,"complete":issues.is_empty(),"issues":issues});
    if let Some(kind) = limited_kind(
        nodes_stopped,
        calls_truncated,
        symbols_full || imports_full || links_full || shadowed_full,
    ) {
        result["limited"] = json!(kind);
    }
    Ok(result)
}

/// Appends `item` to `list` unless it holds `cap` items already, which sets
/// `full`.
fn push_within(list: &mut Vec<Value>, cap: usize, full: &mut bool, item: Value) {
    if list.len() < cap {
        list.push(item);
    } else {
        *full = true;
    }
}

pub(crate) fn normalize(path: &str) -> Option<String> {
    let mut parts = Vec::new();
    for part in Path::new(path).components() {
        match part {
            Component::Normal(p) => parts.push(p.to_str()?.to_owned()),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            _ => return None,
        }
    }
    Some(parts.join("/"))
}
fn get_items<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn join_dir(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

fn is_src_dir(dir: &str) -> bool {
    dir == "src" || dir.ends_with("/src")
}

fn path_in_dir(path: &str, dir: &str) -> bool {
    dir.is_empty() || (path.starts_with(dir) && path.as_bytes().get(dir.len()) == Some(&b'/'))
}

/// The manifest's paths for Rust resolution, with the files each `lib.rs`
/// and `main.rs` reaches through its `mod` items, walked once per [`graph`]
/// call instead of once per import.
struct RustPaths<'a> {
    files: &'a BTreeSet<String>,
    root_reached: BTreeMap<String, BTreeSet<String>>,
    /// The module paths each Rust file declares (see
    /// [`rust_declared_module_paths`]).
    declared: BTreeMap<String, BTreeSet<String>>,
    /// Every file a crate's `lib.rs` or `main.rs` reaches: a module of that
    /// crate, whatever its name (see [`RustPaths::new`]).
    modules: BTreeSet<String>,
}

impl<'a> RustPaths<'a> {
    fn new(files: &'a BTreeSet<String>, analyses: &serde_json::Map<String, Value>) -> Self {
        let root_reached = files
            .iter()
            .filter(|path| matches!(file_name(path), "lib.rs" | "main.rs"))
            .map(|root| (root.clone(), rust_root_reached_files(root, analyses, files)))
            .collect::<BTreeMap<_, _>>();
        // A lib.rs or main.rs that a root in another folder reaches is a
        // module (`pub mod main;` in src/cli/mod.rs): its own walk starts
        // from the wrong folder, so only the trees of the other roots count.
        // A lib.rs, main.rs or build.rs beside a root is the root of a target
        // of its own (`mod lib;` in main.rs, `mod build;` in lib.rs) and
        // never counts as a module.
        let mut declared_roots = BTreeSet::new();
        for (root, reached) in &root_reached {
            for file in reached {
                if !is_rust_root_sibling(root, file) {
                    declared_roots.insert(file.as_str());
                }
            }
        }
        let mut modules = BTreeSet::new();
        for (root, reached) in &root_reached {
            if declared_roots.contains(root.as_str()) {
                continue;
            }
            for file in reached {
                if !is_rust_root_sibling(root, file) {
                    modules.insert(file.clone());
                }
            }
        }
        let declared = analyses
            .iter()
            .filter(|(path, _)| path.ends_with(".rs"))
            .map(|(path, analysis)| (path.clone(), rust_declared_module_paths(analysis)))
            .collect();
        Self {
            files,
            root_reached,
            declared,
            modules,
        }
    }

    fn contains(&self, path: &str) -> bool {
        self.files.contains(path)
    }

    /// Whether the `mod` tree of `root` (a `lib.rs` or `main.rs`) reaches
    /// `path`.
    fn root_reaches(&self, root: &str, path: &str) -> bool {
        self.root_reached
            .get(root)
            .is_some_and(|files| files.contains(path))
    }

    /// Whether a `lib.rs` or `main.rs` declares `path` as a module, also
    /// through an inline `mod name { .. }` block that has no file of its own.
    fn is_crate_module(&self, path: &str) -> bool {
        self.modules.contains(path)
    }

    /// Whether `root` declares a module whose path from `root` begins
    /// `rel_parts` (`mod a { mod b; }` covers `a`, `a/b` and `a/b/c`).
    fn declares_module_prefix(&self, root: &str, rel_parts: &[&str]) -> bool {
        let Some(declared) = self.declared.get(root) else {
            return false;
        };
        (1..=rel_parts.len()).any(|len| declared.contains(&rel_parts[..len].join("/")))
    }
}

/// Whether `file` is a `lib.rs`, `main.rs` or `build.rs` in the folder of
/// the crate root `root`: the root of a target of its own.
fn is_rust_root_sibling(root: &str, file: &str) -> bool {
    parent_dir(file) == parent_dir(root)
        && matches!(file_name(file), "lib.rs" | "main.rs" | "build.rs")
}

fn dir_is_not_rust_submodule(dir: &str, paths: &RustPaths<'_>) -> bool {
    dir.is_empty()
        || (!paths.contains(&format!("{dir}.rs")) && !paths.contains(&format!("{dir}/mod.rs")))
}

fn is_rust_package_dir_with_build(dir: &str, paths: &RustPaths<'_>) -> bool {
    let build = join_dir(dir, "build.rs");
    !is_src_dir(dir)
        && paths.contains(&build)
        && !paths.is_crate_module(&build)
        && dir_is_not_rust_submodule(dir, paths)
}

/// Whether `dir` holds a `lib.rs` or `main.rs` that is a crate root, not a
/// module of that name (`pub mod main;` in src/cli/mod.rs).
fn rust_dir_has_crate_root_file(dir: &str, paths: &RustPaths<'_>) -> bool {
    ["lib.rs", "main.rs"]
        .into_iter()
        .map(|name| join_dir(dir, name))
        .any(|file| paths.contains(&file) && !paths.is_crate_module(&file))
}

fn rust_enclosing_src(path: &str, paths: &RustPaths<'_>) -> Option<String> {
    let mut dir = parent_dir(path);
    loop {
        let src_dir = join_dir(dir, "src");
        if paths.contains(&join_dir(&src_dir, "lib.rs"))
            || paths.contains(&join_dir(&src_dir, "main.rs"))
        {
            return path_in_dir(path, &src_dir).then_some(src_dir);
        }
        if (!is_src_dir(dir)
            && rust_dir_has_crate_root_file(dir, paths)
            && dir_is_not_rust_submodule(dir, paths))
            || is_rust_package_dir_with_build(dir, paths)
        {
            return None;
        }
        if dir.is_empty() {
            break;
        }
        dir = parent_dir(dir);
    }
    let parent = parent_dir(path);
    is_src_dir(parent).then(|| parent.to_owned())
}

fn is_rust_build_script(path: &str, paths: &RustPaths<'_>) -> bool {
    file_name(path) == "build.rs"
        && !paths.is_crate_module(path)
        && rust_enclosing_src(path, paths).is_none()
        && dir_is_not_rust_submodule(parent_dir(path), paths)
}

fn is_standalone_rust_target(path: &str, paths: &RustPaths<'_>) -> bool {
    let dir = parent_dir(path);
    let in_src = rust_enclosing_src(path, paths).is_some();
    let target_dir = dir == "src/bin"
        || dir.ends_with("/src/bin")
        || (!in_src
            && (matches!(dir, "tests" | "examples" | "benches")
                || dir.ends_with("/tests")
                || dir.ends_with("/examples")
                || dir.ends_with("/benches")));
    target_dir && !paths.contains(&format!("{dir}.rs")) && !paths.contains(&format!("{dir}/mod.rs"))
}

fn is_rust_crate_root_file(path: &str, paths: &RustPaths<'_>) -> bool {
    matches!(file_name(path), "lib.rs" | "main.rs")
        || is_rust_build_script(path, paths)
        || is_standalone_rust_target(path, paths)
}

fn rust_mod_declarations(analysis: &Value) -> Vec<(Vec<&str>, &str)> {
    let mut out = Vec::new();
    for imp in get_items(analysis, "imports") {
        if !imp
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
        {
            continue;
        }
        let Some(name) = imp.get("module").and_then(Value::as_str) else {
            continue;
        };
        if name.is_empty() || imp.get("namespace").and_then(Value::as_str) != Some(name) {
            continue;
        }
        let mod_path = imp
            .get("mod_path")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        out.push((mod_path, name));
    }
    out
}

fn rust_root_reached_files(
    root_file: &str,
    analyses: &serde_json::Map<String, Value>,
    paths: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut reached = BTreeSet::new();
    let mut stack = vec![root_file.to_owned()];
    while let Some(curr) = stack.pop() {
        let Some(analysis) = analyses.get(&curr) else {
            continue;
        };
        let base_dir = if curr == root_file || file_name(&curr) == "mod.rs" {
            parent_dir(&curr).to_owned()
        } else {
            curr.strip_suffix(".rs").unwrap_or(&curr).to_owned()
        };
        for (mod_path, name) in rust_mod_declarations(analysis) {
            let mut dir = base_dir.clone();
            for seg in mod_path {
                dir = join_dir(&dir, seg);
            }
            let mod_base = join_dir(&dir, name);
            for candidate in [format!("{mod_base}.rs"), format!("{mod_base}/mod.rs")] {
                if paths.contains(&candidate)
                    && candidate != root_file
                    && reached.insert(candidate.clone())
                {
                    stack.push(candidate);
                }
            }
        }
    }
    reached
}

/// The module paths a file declares with `mod` items, as `a/b` for
/// `mod a { mod b; }`.
fn rust_declared_module_paths(analysis: &Value) -> BTreeSet<String> {
    rust_mod_declarations(analysis)
        .into_iter()
        .map(|(mut mod_path, name)| {
            mod_path.push(name);
            mod_path.join("/")
        })
        .collect()
}

fn rust_crate_root_dir(
    path: &str,
    paths: &RustPaths<'_>,
    build_reached: &BTreeMap<String, BTreeSet<String>>,
) -> Option<String> {
    if is_rust_crate_root_file(path, paths) {
        return Some(parent_dir(path).to_owned());
    }
    let stop_at = rust_enclosing_src(path, paths);
    let mut dir = parent_dir(path);
    loop {
        let has_lib_or_main =
            paths.contains(&join_dir(dir, "lib.rs")) || paths.contains(&join_dir(dir, "main.rs"));
        let build = join_dir(dir, "build.rs");
        let reached_by_build = build_reached
            .get(&build)
            .is_some_and(|files| files.contains(path));
        if has_lib_or_main || reached_by_build {
            return Some(dir.to_owned());
        }
        let src_dir = join_dir(dir, "src");
        let is_pkg_boundary = paths.contains(&join_dir(&src_dir, "lib.rs"))
            || paths.contains(&join_dir(&src_dir, "main.rs"))
            || is_rust_package_dir_with_build(dir, paths);
        if stop_at.as_deref() == Some(dir) || is_pkg_boundary || dir.is_empty() {
            break;
        }
        dir = parent_dir(dir);
    }
    stop_at
}

fn rust_mod_dir(path: &str, paths: &RustPaths<'_>) -> String {
    if is_rust_crate_root_file(path, paths) || file_name(path) == "mod.rs" {
        parent_dir(path).to_owned()
    } else {
        path.strip_suffix(".rs").unwrap_or(path).to_owned()
    }
}

fn rust_root_declares_mod(
    analyses: &serde_json::Map<String, Value>,
    root_file: &str,
    top_mod: &str,
) -> bool {
    analyses.get(root_file).is_some_and(|analysis| {
        rust_mod_declarations(analysis)
            .into_iter()
            .any(|(mod_path, name)| mod_path.is_empty() && name == top_mod)
    })
}

fn split_dir_parts(dir: &str) -> Vec<&str> {
    if dir.is_empty() {
        Vec::new()
    } else {
        dir.split('/').collect()
    }
}

fn rust_module_files(
    parts: &[&str],
    crate_root: Option<&str>,
    importing_path: &str,
    analyses: &serde_json::Map<String, Value>,
    paths: &RustPaths<'_>,
    build_reached: &BTreeMap<String, BTreeSet<String>>,
) -> BTreeSet<String> {
    let base = parts.join("/");
    let mut found = BTreeSet::new();
    if let Some(root) = crate_root
        && base == root
    {
        if is_standalone_rust_target(importing_path, paths)
            || is_rust_build_script(importing_path, paths)
        {
            found.insert(importing_path.to_owned());
            return found;
        }
        let lib = join_dir(root, "lib.rs");
        let main = join_dir(root, "main.rs");
        let build = join_dir(root, "build.rs");
        let has_lib = paths.contains(&lib);
        let has_main = paths.contains(&main);
        let in_build = build_reached
            .get(&build)
            .is_some_and(|files| files.contains(importing_path));
        if in_build {
            found.insert(build);
            if has_lib && paths.root_reaches(&lib, importing_path) {
                found.insert(lib);
            }
            if has_main && paths.root_reaches(&main, importing_path) {
                found.insert(main);
            }
            return found;
        }
        match (has_lib, has_main) {
            (true, false) => {
                found.insert(lib);
            }
            (false, true) => {
                found.insert(main);
            }
            (true, true) => {
                if importing_path == lib || importing_path == main {
                    found.insert(importing_path.to_owned());
                } else {
                    let rel = if root.is_empty() {
                        importing_path
                    } else {
                        importing_path
                            .strip_prefix(&format!("{root}/"))
                            .unwrap_or("")
                    };
                    let first = rel.split('/').next().unwrap_or("");
                    let top_mod = first.strip_suffix(".rs").unwrap_or(first);
                    let in_lib =
                        !top_mod.is_empty() && rust_root_declares_mod(analyses, &lib, top_mod);
                    let in_main =
                        !top_mod.is_empty() && rust_root_declares_mod(analyses, &main, top_mod);
                    match (in_lib, in_main) {
                        (true, false) => {
                            found.insert(lib);
                        }
                        (false, true) => {
                            found.insert(main);
                        }
                        _ => {
                            found.insert(lib);
                            found.insert(main);
                        }
                    }
                }
            }
            (false, false) => {}
        }
        return found;
    }
    if base.is_empty() {
        return found;
    }
    let mut build_only_scope: Option<&BTreeSet<String>> = None;
    if let Some(root) = crate_root {
        if is_standalone_rust_target(importing_path, paths)
            || is_rust_build_script(importing_path, paths)
        {
            let crate_parts = split_dir_parts(root);
            if parts.len() > crate_parts.len()
                && parts.starts_with(&crate_parts)
                && !paths.declares_module_prefix(importing_path, &parts[crate_parts.len()..])
            {
                return found;
            }
        } else {
            let build = join_dir(root, "build.rs");
            if let Some(files) = build_reached.get(&build)
                && files.contains(importing_path)
            {
                let lib = join_dir(root, "lib.rs");
                let main = join_dir(root, "main.rs");
                let in_lib = paths.contains(&lib) && paths.root_reaches(&lib, importing_path);
                let in_main = paths.contains(&main) && paths.root_reaches(&main, importing_path);
                if !in_lib && !in_main {
                    build_only_scope = Some(files);
                }
            }
        }
    }
    for p in [format!("{base}.rs"), format!("{base}/mod.rs")] {
        if !paths.contains(&p) {
            continue;
        }
        if let Some(scope) = build_only_scope
            && !scope.contains(&p)
        {
            continue;
        }
        if crate_root.is_none() && is_standalone_rust_target(&p, paths) {
            continue;
        }
        found.insert(p);
    }
    found
}

fn resolve_rust_imports(
    path: &str,
    module: &str,
    mod_path: &[&str],
    has_bindings: bool,
    analyses: &serde_json::Map<String, Value>,
    paths: &RustPaths<'_>,
    build_reached: &BTreeMap<String, BTreeSet<String>>,
) -> BTreeSet<String> {
    if module.is_empty() || module.starts_with("::") {
        return BTreeSet::new();
    }
    let segments: Vec<&str> = module.split("::").collect();
    if segments.iter().any(|seg| seg.is_empty()) {
        return BTreeSet::new();
    }
    let crate_root = rust_crate_root_dir(path, paths, build_reached);
    let mod_dir = rust_mod_dir(path, paths);
    let crate_parts = crate_root.as_deref().map(split_dir_parts);
    let mut mod_parts = split_dir_parts(&mod_dir);
    mod_parts.extend(mod_path.iter().copied());
    let (mut parts, start_idx) = match segments[0] {
        "crate" => {
            let Some(cp) = crate_parts.clone() else {
                return BTreeSet::new();
            };
            (cp, 1)
        }
        "self" => (mod_parts, 1),
        _ => (mod_parts, 0),
    };
    let min_depth = crate_parts
        .as_ref()
        .filter(|cp| parts.starts_with(cp))
        .map_or(0, Vec::len);
    let mut seen_ident = false;
    for &seg in &segments[start_idx..] {
        match seg {
            "self" => {}
            "super" => {
                if seen_ident || parts.len() <= min_depth {
                    return BTreeSet::new();
                }
                parts.pop();
            }
            "crate" => return BTreeSet::new(),
            _ => {
                if seg == "." || seg == ".." || seg.contains('/') || seg.contains('\\') {
                    return BTreeSet::new();
                }
                seen_ident = true;
                parts.push(seg);
            }
        }
    }
    let mut targets = rust_module_files(
        &parts,
        crate_root.as_deref(),
        path,
        analyses,
        paths,
        build_reached,
    );
    if targets.is_empty() && has_bindings && seen_ident && parts.len() > min_depth {
        targets = rust_module_files(
            &parts[..parts.len() - 1],
            crate_root.as_deref(),
            path,
            analyses,
            paths,
            build_reached,
        );
    }
    targets
}

/// Resolve only unambiguous paths from the caller's authorized manifest.
pub fn graph(analyses: &Value) -> Result<Value> {
    let analyses = analyses
        .as_object()
        .ok_or("Expected analyses keyed by source path")?;
    if analyses.len() > GRAPH_FILE_LIMIT {
        return Err("Graph file limit exceeded".into());
    }
    let paths: BTreeSet<_> = analyses.keys().cloned().collect();
    let rust_paths = RustPaths::new(&paths, analyses);
    let mut build_reached: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for path in &paths {
        if is_rust_build_script(path, &rust_paths) {
            build_reached.insert(
                path.clone(),
                rust_root_reached_files(path, analyses, &paths),
            );
        }
    }
    let mut modules: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for path in &paths {
        if let Some(name) = path.strip_suffix(".py") {
            // importlib's FileFinder tries `<name>/__init__.py` before
            // `<name>.py`, so a regular package shadows a same-named sibling
            // module file (Graphify #3777).
            if paths.contains(&format!("{name}/__init__.py")) {
                continue;
            }
            let name = name.replace('/', ".");
            let name = name.strip_suffix(".__init__").unwrap_or(&name).to_owned();
            for alias in [
                &name,
                name.strip_prefix("src.").unwrap_or(&name),
                name.strip_prefix("lib.").unwrap_or(&name),
            ] {
                modules
                    .entry(alias.to_owned())
                    .or_default()
                    .insert(path.clone());
            }
        }
    }
    let mut edges = Vec::new();
    let mut unresolved = Vec::new();
    let mut seen = BTreeSet::new();
    for (path, analysis) in analyses {
        for (field, relation) in [("imports", "imports"), ("links", "document_link")] {
            for item in get_items(analysis, field) {
                let module = item.get("module").and_then(Value::as_str).unwrap_or("");
                let mut targets = BTreeSet::new();
                // `(imported name, file)` for `from pkg import sub` submodules.
                let mut submodules = Vec::new();
                let mut ambiguous_submodule = false;
                if relation == "imports" && path.ends_with(".py") {
                    let level = item.get("level").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let mut absolute = module.to_owned();
                    if level > 0 {
                        let mut dir: Vec<_> = path.split('/').collect();
                        dir.pop();
                        if level <= dir.len() + 1 {
                            for _ in 1..level {
                                dir.pop();
                            }
                            if !module.is_empty() {
                                dir.push(module);
                            }
                            absolute = dir.join(".");
                        } else {
                            absolute = "<outside-manifest>".into();
                        }
                    }
                    let base = modules.get(&absolute);
                    if let Some(found) = base {
                        targets.extend(found.iter().cloned());
                    }
                    // `from X import name` also imports the submodule `X.name`
                    // when X is a namespace package (no module file) or a
                    // regular package whose `__init__` leaves `name` unbound.
                    let init = base
                        .filter(|found| found.len() == 1)
                        .and_then(|found| found.first())
                        .filter(|p| Path::new(p).file_name().is_some_and(|f| f == "__init__.py"));
                    if base.is_none() || init.is_some() {
                        for name in get_items(item, "names").iter().filter_map(Value::as_str) {
                            if init.is_some_and(|init| {
                                !crate::bindings::leaves_submodule(&analyses[init], name)
                            }) {
                                continue;
                            }
                            let child = if absolute.is_empty() {
                                name.to_owned()
                            } else {
                                format!("{absolute}.{name}")
                            };
                            if let Some(found) = modules.get(&child) {
                                if found.len() == 1 {
                                    submodules
                                        .extend(found.iter().map(|p| (name.to_owned(), p.clone())));
                                } else {
                                    ambiguous_submodule = true;
                                }
                            }
                        }
                    }
                } else if path.ends_with(".rs") && relation == "imports" {
                    let has_bindings = item["bindings"].as_object().is_some_and(|v| !v.is_empty());
                    let mod_path: Vec<&str> = item
                        .get("mod_path")
                        .and_then(Value::as_array)
                        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                        .unwrap_or_default();
                    targets.extend(resolve_rust_imports(
                        path,
                        module,
                        &mod_path,
                        has_bindings,
                        analyses,
                        &rust_paths,
                        &build_reached,
                    ));
                } else {
                    let local = module.split(['#', '?']).next().unwrap_or("");
                    if (relation == "document_link"
                        && !local.is_empty()
                        && !local.contains(':')
                        && !local.starts_with('/'))
                        || local.starts_with('.')
                    {
                        let parent = Path::new(path)
                            .parent()
                            .and_then(Path::to_str)
                            .unwrap_or("");
                        if let Some(base) =
                            normalize(&Path::new(parent).join(local).to_string_lossy())
                        {
                            let mut options = vec![base.clone()];
                            if relation == "imports" && !paths.contains(&base) {
                                let mut roots = vec![base.clone()];
                                for suffix in [".js", ".jsx", ".mjs", ".cjs"] {
                                    if let Some(root) = base.strip_suffix(suffix) {
                                        roots.push(root.to_owned());
                                    }
                                }
                                for root in roots {
                                    for suffix in
                                        ["js", "ts", "tsx", "jsx", "mjs", "cjs", "mts", "cts"]
                                    {
                                        options.push(format!("{root}.{suffix}"));
                                        options.push(format!("{root}/index.{suffix}"));
                                    }
                                }
                            }
                            for p in options {
                                if paths.contains(&p) {
                                    targets.insert(p);
                                }
                            }
                        }
                    }
                }
                if relation == "imports"
                    && targets.is_empty()
                    && !path.ends_with(".py")
                    && !path.ends_with(".rs")
                    && !module.starts_with('.')
                {
                    targets.extend(crate::bindings::configured_targets(
                        path, module, analyses, &paths,
                    ));
                    if targets.is_empty() {
                        targets.extend(crate::bindings::convention_alias_targets(
                            path, module, &paths,
                        ));
                    }
                }
                let line = item.get("line").and_then(Value::as_u64).unwrap_or(1);
                if targets.len() == 1 {
                    let target = targets.into_iter().next().unwrap();
                    if target != *path
                        && seen.insert((path.clone(), target.clone(), line, relation.to_owned()))
                    {
                        edges.push(json!({"source":path,"target":target,"line":line,"kind":relation,"basis":"static_source_resolution","module":module}));
                    }
                } else if targets.len() > 1 || submodules.is_empty() {
                    let reason = if targets.is_empty() && !ambiguous_submodule {
                        "external_or_unresolved"
                    } else {
                        "ambiguous"
                    };
                    unresolved.push(json!({"source":path,"line":item.get("line"),"module":module,"reason":reason}));
                }
                for (name, target) in submodules {
                    if target != *path
                        && seen.insert((path.clone(), target.clone(), line, relation.to_owned()))
                    {
                        edges.push(json!({"source":path,"target":target,"line":line,"kind":relation,"basis":"static_source_resolution","module":module,"submodule":name}));
                    }
                }
            }
        }
    }
    let (symbol_calls, unresolved_calls) = crate::bindings::resolve_calls(analyses, &edges);
    let incomplete: Vec<_> = analyses
        .iter()
        .filter(|(_, v)| v.get("complete").and_then(Value::as_bool) != Some(true))
        .map(|(p, v)| json!({"path":p,"issues":v.get("issues")}))
        .collect();
    let incomplete_files: Vec<_> = incomplete
        .iter()
        .filter_map(|x| x.get("path"))
        .cloned()
        .collect();
    let symbol_count: usize = analyses
        .values()
        .map(|a| get_items(a, "symbols").len())
        .sum();
    Ok(
        json!({"edges":edges,"unresolved":unresolved,"symbol_calls":symbol_calls,"unresolved_calls":unresolved_calls,"coverage":{"files":analyses.len(),"symbols":symbol_count,"incomplete_files":incomplete_files,"incomplete":incomplete},
        "scope":"Static source relationships in the authorized manifest; not a runtime call graph","revision":REVISION}),
    )
}
