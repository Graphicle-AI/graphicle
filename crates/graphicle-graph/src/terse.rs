// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/terse.py
//! Terse `file:line` lookups (Graphify 0.9.127, dcea6295; 0.9.128, #5863
//! 33a7db70 and #5848 89ef1222): `def`, `callers`, `callees`, `chain`,
//! `importers`, `tests` and `outline` read an existing graph.json and print
//! one answer per line in the shape a text search prints, a cheap
//! alternative to `query` for a precise structural question.
//!
//! The commands only read the graph: they never build or change it, touch
//! an extractor or the AST cache, or call a model or the network.
//!
//! `callers` does not trust the graph alone: its call edges can miss call
//! sites, so it scans the project's source files of the target's language
//! family for `NAME(` and lists every call line the graph has no edge for
//! (a graph miss). Upstream runs `rg` for this; Graphicle scans in-process
//! and starts no other program.
//!
//! Every file read (the source line shown next to an answer, and the
//! `callers` scan) is confined as the `section` command's reads are
//! ([`crate::sections`]): the root is the section root of the graph (a root
//! marker may only narrow it), a path on another machine is refused before
//! any filesystem call, a path or link that leaves the root is refused after
//! resolution, files above [`MAX_READ_BYTES`] are not read, control
//! characters other than tab are stripped and secrets redacted. The scan
//! follows no link, skips hidden entries, the folders the scan skips, files
//! the project's `.gitignore` / `.graphicleignore` rules exclude, sensitive
//! files and binary files.
use serde_json::Value;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

/// `EXIT_OK`.
pub const EXIT_OK: i32 = 0;
/// `EXIT_AMBIGUOUS`, as `query`, `path` and `explain`.
pub const EXIT_AMBIGUOUS: i32 = crate::cli::EXIT_AMBIGUOUS;
/// `EXIT_NOT_FOUND`, as `query`, `path` and `explain`.
pub const EXIT_NOT_FOUND: i32 = crate::cli::EXIT_NOT_FOUND;

/// `TERSE_COMMANDS`.
pub const TERSE_COMMANDS: [&str; 7] = [
    "def",
    "callers",
    "callees",
    "chain",
    "importers",
    "tests",
    "outline",
];

/// The largest file these commands read, in bytes (10 MiB, the engine's
/// text cap [`crate::security::MAX_TEXT_BYTES`]). Graphicle's own limit:
/// upstream reads any size.
pub const MAX_READ_BYTES: u64 = crate::sections::MAX_READ_BYTES;

/// `CALL_RELATIONS`: one symbol calling another (`method` is containment).
const CALL_RELATIONS: [&str; 2] = ["calls", "indirect_call"];
/// `IMPORT_RELATIONS`.
const IMPORT_RELATIONS: [&str; 2] = ["imports", "imports_from"];
/// `_NON_SYMBOL_FILE_TYPES`: prose or evidence attached to a file, never a
/// definition or an outline entry.
const NON_SYMBOL_FILE_TYPES: [&str; 7] = [
    "rationale",
    "section",
    "doc",
    "paper",
    "image",
    "video",
    "url",
];

const JS_TS: &[&str] = &[
    "*.ts", "*.tsx", "*.mts", "*.cts", "*.js", "*.jsx", "*.mjs", "*.cjs",
];
const C_CPP: &[&str] = &[
    "*.c", "*.h", "*.cc", "*.cpp", "*.cxx", "*.hpp", "*.hh", "*.hxx", "*.ino",
];
const PY: &[&str] = &["*.py", "*.pyi"];
const KT: &[&str] = &["*.kt", "*.kts"];
const EX: &[&str] = &["*.ex", "*.exs"];

/// `_EXT_TO_GLOB`: the file-name patterns of the language family an
/// extension belongs to, so the `callers` scan covers the whole family (a
/// function in `util.ts` is called from `App.tsx`, a header's inline
/// function from a `.c` file) and nothing else (#5848).
pub fn ext_to_glob(ext: &str) -> Option<&'static [&'static str]> {
    for family in [JS_TS, C_CPP, PY, KT, EX] {
        if family.iter().any(|g| &g[1..] == ext) {
            return Some(family);
        }
    }
    Some(match ext {
        ".go" => &["*.go"],
        ".java" => &["*.java"],
        ".rb" => &["*.rb"],
        ".rs" => &["*.rs"],
        ".cs" => &["*.cs"],
        ".swift" => &["*.swift"],
        ".php" => &["*.php"],
        ".scala" => &["*.scala"],
        ".dart" => &["*.dart"],
        _ => return None,
    })
}

/// Every extension [`ext_to_glob`] knows.
pub fn known_extensions() -> Vec<&'static str> {
    let mut out = vec![];
    for family in [JS_TS, C_CPP, PY, KT, EX] {
        out.extend(family.iter().map(|g| &g[1..]));
    }
    out.extend([
        ".go", ".java", ".rb", ".rs", ".cs", ".swift", ".php", ".scala", ".dart",
    ]);
    out
}

/// What a command printed and its exit code.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    pub code: i32,
    pub out: String,
    pub err: String,
}
impl Answer {
    /// A line of the answer. Labels and file names come from the graph as
    /// they are: nothing a terminal acts on is kept.
    fn out(&mut self, line: impl AsRef<str>) {
        self.out
            .push_str(&crate::terminal_text::plain(line.as_ref()));
        self.out.push('\n');
    }
    fn err(&mut self, line: impl AsRef<str>) {
        self.err
            .push_str(&crate::terminal_text::plain(line.as_ref()));
        self.err.push('\n');
    }
    fn done(mut self, code: i32) -> Self {
        self.code = code;
        self
    }
}

/// One call line a scan found: (path relative to the root with `/`, 1-based
/// line, the line's text trimmed).
pub type Hit = (String, u64, String);

/// `TerseGraph`: a read-only view of a graph.json's raw nodes and links.
/// The raw links keep every parallel edge and the call site (`source_file`
/// and `source_location` on the edge), which is what an answer prints.
pub struct TerseGraph {
    /// The folder reads are confined to; `None` reads nothing.
    root: Option<PathBuf>,
    nodes: HashMap<String, Value>,
    order: Vec<String>,
    links: Vec<Value>,
    /// Indices into `links` for call-relation edges keyed by callee id
    /// (including `edge_src` when `reverse_call` is truthy).
    call_edges_by_tgt: HashMap<String, Vec<usize>>,
    /// Indices into `links` for `method` / `contains` edges keyed by source id.
    member_edges_by_src: HashMap<String, Vec<usize>>,
    /// The lines of the file read last (`source_file`, lines): one file at a
    /// time, so a command that prints lines from many files holds one.
    lines: RefCell<Option<(String, Vec<String>)>>,
    /// Files the extractor flagged as partially extracted (a syntax-error
    /// region cost them symbols), by `/`-normalised source file: the record
    /// rides on the file node, so lookups warn instead of presenting an
    /// incomplete map as whole (Graphify 0.9.132, #6182).
    partial_files: HashMap<String, Value>,
}

fn truthy(v: &Value) -> bool {
    crate::build::truthy(v)
}

fn text(v: &Value) -> String {
    if crate::build::truthy(v) {
        crate::python_compat::string(v)
    } else {
        String::new()
    }
}

fn field(v: &Value, key: &str) -> String {
    text(v.get(key).unwrap_or(&Value::Null))
}

/// The text a printed source line may hold: control characters other than
/// tab stripped and secrets redacted, as a section's text.
pub(crate) fn clean(line: &str) -> String {
    let kept = line
        .chars()
        .filter(|c| *c == '\t' || !(('\x00'..='\x1f').contains(c) || *c == '\x7f'))
        .collect::<String>();
    crate::security::redact_secrets(&kept)
}

/// The text of `path`, read with the section command's guards, or `None`
/// when it is refused, too large, unreadable or binary.
///
/// The file is opened as [`crate::fsutil::open_local`] opens it (a link to
/// another machine refused, no link followed at the last part, a named pipe
/// not waited on) and must be a regular file; at most [`MAX_READ_BYTES`] + 1
/// bytes are read, so a file that grew past the limit after it was checked,
/// or a device, is refused rather than read to its end. Decoded as
/// [`crate::extractors::base::read_source_text`] decodes.
fn read_confined(path: &Path) -> Option<String> {
    if !crate::inputs::is_file(path) {
        return None;
    }
    crate::inputs::content(path);
    let text = crate::sections::read_bounded(path).ok()?;
    (!text.contains('\0')).then_some(text)
}

impl TerseGraph {
    /// A view over `raw` (`nodes` and `links`, or `edges`), reading files
    /// under `root` (canonicalized here; `None` when it cannot be, or is on
    /// another machine).
    pub fn new(raw: &Value, root: &Path) -> Self {
        let mut nodes = HashMap::new();
        let mut order = vec![];
        let mut partial_files = HashMap::new();
        for n in raw["nodes"].as_array().into_iter().flatten() {
            if let Some(info) = n.get("partial_extraction").filter(|i| i.is_object())
                && truthy(&n["source_file"])
            {
                partial_files.insert(
                    norm_path(&crate::python_compat::string(&n["source_file"])),
                    info.clone(),
                );
            }
            let id = &n["id"];
            if id.is_null() {
                continue;
            }
            let id = crate::python_compat::string(id);
            if nodes.insert(id.clone(), n.clone()).is_none() {
                order.push(id);
            }
        }
        let links = if crate::build::truthy(&raw["links"]) {
            &raw["links"]
        } else {
            &raw["edges"]
        };
        let links_vec = links.as_array().cloned().unwrap_or_default();
        let mut call_edges_by_tgt: HashMap<String, Vec<usize>> = HashMap::new();
        let mut member_edges_by_src: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, e) in links_vec.iter().enumerate() {
            if Self::relation_in(e, &CALL_RELATIONS) {
                call_edges_by_tgt
                    .entry(Self::edge_tgt(e))
                    .or_default()
                    .push(i);
                if truthy(&e["reverse_call"]) {
                    call_edges_by_tgt
                        .entry(Self::edge_src(e))
                        .or_default()
                        .push(i);
                }
            }
            if matches!(e["relation"].as_str(), Some("method" | "contains")) {
                member_edges_by_src
                    .entry(Self::edge_src(e))
                    .or_default()
                    .push(i);
            }
        }
        let root = (!crate::fsutil::is_unc_like(root))
            .then(|| root.canonicalize().ok())
            .flatten()
            .filter(|r| !crate::fsutil::is_unc_like(r));
        Self {
            root,
            nodes,
            order,
            links: links_vec,
            call_edges_by_tgt,
            member_edges_by_src,
            lines: RefCell::new(None),
            partial_files,
        }
    }

    /// The partial-extraction records, by `/`-normalised source file.
    pub fn partial_files(&self) -> &HashMap<String, Value> {
        &self.partial_files
    }

    /// The folder reads are confined to.
    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    fn node(&self, id: &str) -> Option<&Value> {
        self.nodes.get(id)
    }

    fn nodes(&self) -> impl Iterator<Item = &Value> {
        self.order.iter().filter_map(|id| self.nodes.get(id))
    }

    /// `edge_src`: `_src` when the link carries one (a canonicalized legacy
    /// file flips the arc), else `source`.
    pub fn edge_src(e: &Value) -> String {
        Self::end(e, "_src", "source")
    }

    pub fn edge_tgt(e: &Value) -> String {
        Self::end(e, "_tgt", "target")
    }

    /// The marker when it is set: a missing, null or empty marker falls
    /// back to the plain end (Graphify 0.9.129, #5905); any other value,
    /// `0` included, is the end.
    fn end(e: &Value, marker: &str, key: &str) -> String {
        match e.get(marker) {
            Some(v) if !v.is_null() && v.as_str() != Some("") => crate::python_compat::string(v),
            _ => crate::python_compat::string(e.get(key).unwrap_or(&Value::Null)),
        }
    }

    /// The call sites of a dropped mutual-call leg: its `reverse_call`
    /// stamp's sites that name a file, else (an older stamp) the definition
    /// of `fallback`, never the kept edge's site (Graphify 0.9.130, #5966).
    fn reverse_call_sites(&self, e: &Value, fallback: &str) -> Vec<Site> {
        let stamp = &e["reverse_call"];
        let sites: Vec<Site> = if stamp.is_object() {
            edge_sites(stamp)
                .into_iter()
                .filter(|(f, _)| !f.is_empty())
                .collect()
        } else {
            vec![]
        };
        if !sites.is_empty() {
            return sites;
        }
        let node = self.node(fallback).unwrap_or(&Value::Null);
        vec![(
            field(node, "source_file"),
            loc_to_int(&node["source_location"]),
        )]
    }

    fn relation_in(e: &Value, relations: &[&str]) -> bool {
        e["relation"]
            .as_str()
            .is_some_and(|r| relations.contains(&r))
    }

    fn label_of(&self, id: &str) -> String {
        self.node(id)
            .map(|n| field(n, "label"))
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| id.to_string())
    }

    /// `source_line`: the trimmed text of `source_file` at 1-based `line`,
    /// or `""`. The file is read through the section command's confinement
    /// ([`crate::sections`]); the last file read is kept for the next line.
    pub fn source_line(&self, source_file: &str, line: Option<u64>) -> String {
        let (Some(line), Some(root)) = (line.filter(|l| *l > 0), self.root.as_deref()) else {
            return String::new();
        };
        if source_file.is_empty() {
            return String::new();
        }
        let mut cache = self.lines.borrow_mut();
        if cache.as_ref().is_none_or(|(file, _)| file != source_file) {
            let lines = crate::sections::resolve_inside(source_file, root)
                .and_then(|path| read_confined(&path))
                .map(|text| {
                    crate::fsutil::split_lines(&text)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            *cache = Some((source_file.to_string(), lines));
        }
        let lines = cache.as_ref().map_or(&[][..], |(_, lines)| &lines[..]);
        usize::try_from(line - 1)
            .ok()
            .and_then(|i| lines.get(i))
            .map(|l| clean(l.trim()))
            .unwrap_or_default()
    }
}

/// `load_graph`: the graph at `path` (the engine's size cap applies), or the
/// message to print.
pub fn load_graph(path: &Path) -> Result<TerseGraph, String> {
    crate::stored_paths::check_graph_file(path).map_err(|e| format!("error: {e}"))?;
    if !crate::fsutil::may_follow(path) {
        return Err(format!(
            "error: refusing unsafe graph path: {}",
            path.display()
        ));
    }
    let limit = crate::security::own_graph_read_limit(path).map_err(|e| format!("error: {e}"))?;
    let bytes = match crate::fsutil::read_local_bounded(path, limit) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("error: {}", crate::cli::graph_not_found(path)));
        }
        Err(e) => return Err(format!("error: could not load graph: {e}")),
    };
    let mut raw: Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("error: could not load graph: {e}"))?;
    if !raw.is_object() {
        return Err("error: could not load graph: not a JSON object".into());
    }
    for key in ["links", "edges"] {
        if let Some(links) = raw.get_mut(key).and_then(Value::as_array_mut) {
            crate::extractors::evidence::filter_links(links);
        }
    }
    Ok(TerseGraph::new(&raw, &crate::sections::section_root(path)))
}

/// `_loc_to_int`: `L12` or `12` to 12.
fn loc_to_int(loc: &Value) -> Option<u64> {
    let s = text(loc);
    let digits = s.strip_prefix('L').unwrap_or(&s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// `_symbol_of_label`: `normalize_id()` -> `normalize_id`, `.resolve()` ->
/// `resolve`, `Foo.bar()` -> `Foo.bar`.
fn symbol_of_label(label: &str) -> String {
    let s = label.trim();
    let s = s.strip_suffix("()").unwrap_or(s);
    s.trim_start_matches('.').to_string()
}

/// `_simple`: the last dotted part.
fn simple(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

fn norm_path(path: &str) -> String {
    path.replace('\\', "/")
}

/// `_basename`, of the `/`-normalised path.
fn basename(path: &str) -> String {
    let p = norm_path(path);
    p.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string()
}

/// `name.rsplit(".", 1)[0]`.
fn stem_of(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(head, _)| head)
}

/// `_parse_name`: `FILE:NAME` with exactly one colon and both sides
/// non-empty is a file filter and a symbol; anything else is the symbol.
fn parse_name(name: &str) -> (Option<&str>, &str) {
    if name.matches(':').count() == 1
        && let Some((left, right)) = name.split_once(':')
        && !left.is_empty()
        && !right.is_empty()
    {
        return (Some(left), right);
    }
    (None, name)
}

fn node_sort_key(n: &Value) -> (String, u64, String, String) {
    (
        field(n, "source_file"),
        loc_to_int(&n["source_location"]).unwrap_or(0),
        field(n, "label"),
        field(n, "id"),
    )
}

fn non_symbol(n: &Value) -> bool {
    n["file_type"]
        .as_str()
        .is_some_and(|t| NON_SYMBOL_FILE_TYPES.contains(&t))
}

/// `resolve`: every definition node `name` matches. A trailing `()` is
/// ignored; `Class.method` matches a label's dotted tail or a method whose
/// class the `method` edge names; `FILE:NAME` keeps nodes whose source
/// file's name or stem is `FILE`; a bare name matches the last dotted part.
pub fn resolve<'g>(graph: &'g TerseGraph, name: &str) -> Vec<&'g Value> {
    let (file_filter, sym) = parse_name(name);
    let sym = symbol_of_label(sym);
    let has_dot = sym.contains('.');
    let sym_simple = simple(&sym).to_string();
    let class_part = if has_dot {
        sym.rsplit_once('.').map_or("", |(c, _)| c).to_string()
    } else {
        String::new()
    };
    let filter = file_filter.map(|f| {
        let bn = basename(f);
        let stem = stem_of(&bn).to_string();
        [bn, stem]
    });
    let mut class_of: HashMap<String, String> = HashMap::new();
    if has_dot {
        for e in &graph.links {
            if e["relation"] == "method" {
                let cls = graph
                    .node(&TerseGraph::edge_src(e))
                    .map(|n| field(n, "label"))
                    .unwrap_or_default();
                class_of.insert(TerseGraph::edge_tgt(e), symbol_of_label(&cls));
            }
        }
    }
    let mut matches = vec![];
    for node in graph.nodes() {
        let label = field(node, "label");
        if label.is_empty() || non_symbol(node) {
            continue;
        }
        let node_sym = symbol_of_label(&label);
        if node_sym.is_empty() {
            continue;
        }
        let ok = if has_dot {
            let label_ok = node_sym == sym || node_sym.ends_with(&format!(".{sym}"));
            let edge_cls = class_of
                .get(&field(node, "id"))
                .map(String::as_str)
                .unwrap_or("");
            let edge_ok = simple(&node_sym) == sym_simple
                && !edge_cls.is_empty()
                && (edge_cls == class_part || edge_cls.ends_with(&format!(".{class_part}")));
            label_ok || edge_ok
        } else {
            node_sym == sym || simple(&node_sym) == sym_simple
        };
        if !ok {
            continue;
        }
        if let Some(wanted) = &filter {
            let bn = basename(&field(node, "source_file"));
            if !wanted.contains(&bn) && !wanted.iter().any(|w| w == stem_of(&bn)) {
                continue;
            }
        }
        matches.push(node);
    }
    matches.sort_by_key(|n| node_sort_key(n));
    let mut seen = HashSet::new();
    matches.retain(|n| seen.insert(field(n, "id")));
    matches
}

fn fmt_def(graph: &TerseGraph, node: &Value) -> String {
    let sf = field(node, "source_file");
    let line = loc_to_int(&node["source_location"]);
    let loc = match line {
        Some(l) if l > 0 => format!("{sf}:{l}"),
        _ if sf.is_empty() => "(unknown)".to_string(),
        _ => sf.clone(),
    };
    let text = graph.source_line(&sf, line);
    if text.is_empty() {
        loc
    } else {
        format!("{loc}  {text}")
    }
}

/// `_partial_note`: the warning for an answer drawn from a file that lost
/// symbols to a syntax-error region, or `None` (Graphify 0.9.132, #6182).
fn partial_note(graph: &TerseGraph, source_file: &str) -> Option<String> {
    let info = graph.partial_files.get(&norm_path(source_file))?;
    if !truthy(info) {
        return None;
    }
    let line = &info["error_line"];
    let place = if truthy(line) {
        format!(
            "syntax error at line {}",
            crate::python_compat::string(line)
        )
    } else {
        "syntax error".to_string()
    };
    Some(format!(
        "note: {source_file} was partially extracted ({place}; {} symbol(s) kept); its symbols may be missing from this graph",
        crate::python_compat::string(info.get("symbols_extracted").unwrap_or(&Value::Null))
    ))
}

fn not_found(a: &mut Answer, name: &str) -> i32 {
    let (file_filter, sym) = parse_name(name);
    let sym = symbol_of_label(sym);
    a.err(format!("not found: no symbol matching '{name}'"));
    a.err(format!(
        "  try `{program} def {sym}`, or `{program} outline {}` to list a file's symbols",
        file_filter.unwrap_or("<file>"),
        program = crate::cli::program()
    ));
    EXIT_NOT_FOUND
}

fn report_ambiguous(a: &mut Answer, name: &str, nodes: &[&Value], graph: &TerseGraph) -> i32 {
    a.err(format!(
        "ambiguous: '{name}' matches {} definitions; disambiguate with Class.method or FILE:NAME:",
        nodes.len()
    ));
    for n in nodes {
        a.err(format!("  {}", fmt_def(graph, n)));
    }
    EXIT_AMBIGUOUS
}

type Site = (String, Option<u64>);

/// `_edge_sites`: every (file, line) an edge was seen at, its own first,
/// then each `also_seen` entry.
fn edge_sites(edge: &Value) -> Vec<Site> {
    let own = field(edge, "source_file");
    let mut sites = vec![];
    let mut seen = HashSet::new();
    let mut add = |f: &str, ln: Option<u64>| {
        let key = (norm_path(f), ln);
        if seen.insert(key.clone()) {
            sites.push(key);
        }
    };
    add(&own, loc_to_int(&edge["source_location"]));
    if let Some(also) = edge["also_seen"].as_array() {
        for ev in also.iter().filter(|v| v.is_object()) {
            let f = field(ev, "source_file");
            add(
                if f.is_empty() { &own } else { &f },
                loc_to_int(&ev["source_location"]),
            );
        }
    }
    sites
}

fn site_loc(f: &str, ln: Option<u64>) -> String {
    match ln {
        Some(l) if l > 0 => format!("{f}:{l}"),
        _ => f.to_string(),
    }
}

type Row = (String, Option<u64>, String);

fn sort_rows(rows: &mut [Row]) {
    rows.sort_by(|a, b| (&a.0, a.1.unwrap_or(0), &a.2).cmp(&(&b.0, b.1.unwrap_or(0), &b.2)));
}

/// A call site into a target: (file, line, caller label, caller id).
type CallerRow = (String, Option<u64>, String, String);

/// `_caller_rows`: (file, line, caller label, caller id) of every call site
/// into `target` (the caller id since Graphify 0.9.129, #5921).
fn caller_rows(graph: &TerseGraph, target: &str) -> Vec<CallerRow> {
    let mut rows: Vec<CallerRow> = vec![];
    let mut seen = HashSet::new();
    let Some(indices) = graph.call_edges_by_tgt.get(target) else {
        return rows;
    };
    for &idx in indices {
        let e = &graph.links[idx];
        let (caller_id, sites) = if TerseGraph::edge_tgt(e) == target {
            (TerseGraph::edge_src(e), edge_sites(e))
        } else if truthy(&e["reverse_call"]) && TerseGraph::edge_src(e) == target {
            // The target is called through the reverse-direction leg the
            // undirected build dropped (Graphify 0.9.130, #5966).
            let caller_id = TerseGraph::edge_tgt(e);
            let sites = graph.reverse_call_sites(e, &caller_id);
            (caller_id, sites)
        } else {
            continue;
        };
        let caller = graph.label_of(&caller_id);
        for (f, ln) in sites {
            let key = (f, ln, caller.clone(), caller_id.clone());
            if seen.insert(key.clone()) {
                rows.push(key);
            }
        }
    }
    rows.sort_by(|a, b| {
        (&a.0, a.1.unwrap_or(0), &a.2, &a.3).cmp(&(&b.0, b.1.unwrap_or(0), &b.2, &b.3))
    });
    rows
}

impl TerseGraph {
    /// The line about Rust calls that name this function by path and have no
    /// edge (#133).
    fn unlinked_rust_calls(&self, node: &Value) -> Option<String> {
        use crate::rust_unlinked::{Callee, FIELD};
        let id = field(node, "id");
        // A caller the answer lists is not missing.
        let mut listed = self
            .links
            .iter()
            .filter(|e| Self::relation_in(e, &["calls"]) && Self::edge_tgt(e) == id)
            .map(Self::edge_src)
            .collect::<HashSet<_>>();
        listed.insert(id.clone());
        let callee = Callee::of(&field(node, "label"), &field(node, "source_file"), || {
            let related = |relations: &[&str], of: &HashSet<String>| {
                let edges = self
                    .links
                    .iter()
                    .filter(|e| Self::relation_in(e, relations));
                edges
                    .map(|e| (Self::edge_src(e), Self::edge_tgt(e)))
                    .filter_map(|(a, b)| match (of.contains(&a), of.contains(&b)) {
                        (true, _) => Some(b),
                        (_, true) => Some(a),
                        _ => None,
                    })
                    .collect::<HashSet<_>>()
            };
            let mut owners = related(&["method"], &HashSet::from([id]));
            owners.extend(related(&["implements", "inherits"], &owners));
            owners.iter().map(|owner| self.label_of(owner)).collect()
        })?;
        let others = self.order.iter().filter(|id| !listed.contains(*id));
        callee.note(others.filter_map(|id| {
            let node = self.nodes.get(id)?;
            Some((node.get("source_file")?, node.get(FIELD)?))
        }))
    }
}

/// `cmd_def`: every definition of `name` (ambiguity is the answer here).
pub fn cmd_def(graph: &TerseGraph, name: &str) -> Answer {
    let mut a = Answer::default();
    let nodes = resolve(graph, name);
    if nodes.is_empty() {
        let code = not_found(&mut a, name);
        if !graph.partial_files.is_empty() {
            a.err(format!(
                "note: this graph has {} partially extracted file(s); the symbol may be among their missing symbols",
                graph.partial_files.len()
            ));
        }
        return a.done(code);
    }
    let mut noted = HashSet::new();
    for n in nodes {
        a.out(fmt_def(graph, n));
        let sf = field(n, "source_file");
        if !sf.is_empty()
            && !noted.contains(&sf)
            && let Some(note) = partial_note(graph, &sf)
        {
            a.err(note);
            noted.insert(sf);
        }
    }
    a.done(EXIT_OK)
}

fn resolve_one<'g>(
    graph: &'g TerseGraph,
    name: &str,
    a: &mut Answer,
) -> std::result::Result<&'g Value, i32> {
    let nodes = resolve(graph, name);
    match nodes.len() {
        0 => Err(not_found(a, name)),
        1 => Ok(nodes[0]),
        _ => Err(report_ambiguous(a, name, &nodes, graph)),
    }
}

/// The scan `callers` cross-checks with: `(symbol, root, file patterns)`
/// to the call lines found, or `None` when the scan could not run.
pub type Scanner<'a> = &'a dyn Fn(&str, &Path, Option<&[&str]>) -> Option<Vec<Hit>>;

/// `cmd_callers` with the in-process scan [`scan_call_lines`].
pub fn cmd_callers(graph: &TerseGraph, name: &str, depth: u64) -> Answer {
    cmd_callers_with(graph, name, depth, &scan_call_lines)
}

struct Frame {
    level: u64,
    rows: Vec<CallerRow>,
    i: usize,
}

const MAX_CALLER_DEPTH: u64 = 64;

/// `cmd_callers`: every call site into `name` (callers of callers, indented
/// per hop, up to `depth`), then the source cross-check through `scan`.
pub fn cmd_callers_with(graph: &TerseGraph, name: &str, depth: u64, scan: Scanner) -> Answer {
    let depth = depth.min(MAX_CALLER_DEPTH);
    let mut a = Answer::default();
    let node = match resolve_one(graph, name, &mut a) {
        Ok(n) => n,
        Err(code) => return a.done(code),
    };
    let target = field(node, "id");
    let mut graph_sites: HashSet<(String, u64)> = HashSet::new();
    let mut visited: HashSet<String> = HashSet::from([target.clone()]);
    // Upstream recurses; an explicit stack keeps a deep call tree off the
    // thread's stack and prints the same lines in the same order. Each row
    // recurses only into its own caller, once (Graphify 0.9.129, #5921):
    // a caller's callers come under the first row that names it.
    let frame = |tid: &str, level: u64| Frame {
        rows: caller_rows(graph, tid),
        level,
        i: 0,
    };
    let mut stack = vec![frame(&target, 0)];
    while let Some(top) = stack.last_mut() {
        let Some((f, ln, caller, caller_id)) = top.rows.get(top.i).cloned() else {
            stack.pop();
            continue;
        };
        top.i += 1;
        let level = top.level;
        a.out(format!(
            "{}{}  {caller}",
            "  ".repeat(level as usize),
            site_loc(&f, ln)
        ));
        if level == 0
            && let Some(l) = ln.filter(|l| *l > 0)
        {
            graph_sites.insert((f.clone(), l));
        }
        if level + 1 < depth && visited.insert(caller_id.clone()) {
            stack.push(frame(&caller_id, level + 1));
        }
    }

    let sym = symbol_of_label(parse_name(name).1);
    let sym_simple = simple(&sym).to_string();
    let target_sf = norm_path(&field(node, "source_file"));
    let ext = suffix(&target_sf);
    let globs = ext_to_glob(&ext);
    let hits = match graph.root() {
        Some(root) => scan(&sym_simple, root, globs),
        None => None,
    };
    let Some(hits) = hits else {
        // The scan would list these lines itself (#133).
        if let Some(note) = graph.unlinked_rust_calls(node) {
            a.out(note);
        }
        a.out(
            "note: source cross-check skipped (the project folder could not be read); \
             graph callers may under-report",
        );
        return a.done(EXIT_OK);
    };
    let def_sites: HashSet<(String, Option<u64>)> = resolve(graph, name)
        .iter()
        .map(|n| {
            (
                norm_path(&field(n, "source_file")),
                loc_to_int(&n["source_location"]),
            )
        })
        .collect();
    let def_line = regex::Regex::new(&format!(
        r"^\s*(?:def|func|function|fn|public|private|static).*\b{}\s*\(",
        regex::escape(&sym_simple)
    ))
    .ok();
    let mut misses: Vec<Hit> = hits
        .into_iter()
        .filter(|(f, ln, text)| {
            !graph_sites.contains(&(f.clone(), *ln))
                && !def_sites.contains(&(f.clone(), Some(*ln)))
                && !def_line.as_ref().is_some_and(|rx| rx.is_match(text))
        })
        .collect();
    if misses.is_empty() {
        a.out("source scan agrees");
    } else {
        a.out(format!(
            "source scan found {} call line(s) the graph has no edge for (graph-miss):",
            misses.len()
        ));
        misses.sort_by(|x, y| (&x.0, x.1).cmp(&(&y.0, y.1)));
        for (f, ln, text) in misses {
            a.out(format!("  {f}:{ln}  {}", clean(&text)));
        }
    }
    a.done(EXIT_OK)
}

/// The suffix of a `/` path's file name (`PurePosixPath.suffix`): `.py` for
/// `a/b.py`, empty for `.bashrc` or `Makefile`.
fn suffix(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or("");
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => name[i..].to_string(),
        _ => String::new(),
    }
}

/// The ignore rules of `root` as the scan reads them (the `.gitignore` and
/// `.graphicleignore` files from the repository root down, and git's
/// `info/exclude`), without starting git: the user-wide git excludes file
/// is located by asking git, so it is not read here.
fn ignore_rules(
    root: &Path,
    warnings: &mut crate::detect_ignore::EncodingWarnings,
) -> Option<crate::detect_ignore::IgnoreState> {
    use crate::detect_ignore as ig;
    let ceiling = ig::find_vcs_root(root).unwrap_or_else(|| root.to_path_buf());
    let mut dirs = vec![];
    let mut current = root.to_path_buf();
    loop {
        dirs.push(current.clone());
        if current == ceiling {
            break;
        }
        let Some(parent) = current.parent() else {
            break;
        };
        current = parent.into();
    }
    dirs.reverse();
    let mut patterns = vec![];
    if let Some(exclude) = ig::git_info_exclude(&ceiling) {
        let text = warnings.read(&exclude).ok()?;
        for raw in crate::fsutil::split_lines(&text) {
            let line = ig::parse_gitignore_line(raw);
            if !line.is_empty() {
                patterns.push((ceiling.clone(), line));
            }
        }
    }
    for dir in dirs {
        patterns.extend(ig::load_dir_own_ignore(&dir, true, warnings).ok()?);
    }
    Some(ig::IgnoreState {
        root: root.to_path_buf(),
        patterns,
        explicit: vec![],
        tracked_files: HashSet::new(),
        tracked_dirs: HashSet::new(),
        cache: Default::default(),
        explicit_cache: Default::default(),
        loaded: HashSet::from([root.to_path_buf()]),
        gitignore: true,
        linked_boundaries: HashMap::new(),
    })
}

/// Whether `path`, resolved, is still inside `root` (the probe the
/// extractors run before following a path a file names). `root` is in the
/// scan's spelling ([`crate::fsutil::plain_root`]), and so is the resolved
/// path compared with it.
fn probe_inside(path: &Path, root: &Path) -> bool {
    !crate::fsutil::is_unc_like(path)
        && crate::fsutil::may_follow(path)
        && path.canonicalize().is_ok_and(|real| {
            crate::fsutil::plain_root(&real).starts_with(root) && !crate::fsutil::is_unc_like(&real)
        })
}

/// The in-process replacement for upstream's `_run_rg`: every line of the
/// files under `root` (canonical) whose name matches one of `globs` (any
/// file when `None`) that calls `symbol` (`\bsymbol\s*\(` on one line), as
/// (path relative to `root` with `/`, line, trimmed text). `None` when
/// `root` cannot be read.
///
/// Like `rg`, the scan follows no link and skips hidden entries and binary
/// files; it also skips the folders the extraction scan skips, files the
/// ignore rules exclude, sensitive files and files above
/// [`MAX_READ_BYTES`]. Every file is probed (resolved and checked inside
/// the root) before it is read. An ignore file above [`MAX_READ_BYTES`]
/// fails the scan (`None`) at the root, and excludes its folder below it.
pub fn scan_call_lines(symbol: &str, root: &Path, globs: Option<&[&str]>) -> Option<Vec<Hit>> {
    if crate::fsutil::is_unc_like(root) || !crate::inputs::is_dir(root) {
        return None;
    }
    // Without the verbatim prefix `canonicalize` gives on Windows, so the
    // ignore rules, which compare the scan's spelling, apply to its paths.
    let root = crate::fsutil::plain_root(&root.canonicalize().ok()?);
    if crate::fsutil::is_unc_like(&root) {
        return None;
    }
    let pattern = regex::Regex::new(&format!(r"\b{}\s*\(", regex::escape(symbol))).ok()?;
    // Ignore files are read with the scan's size cap: a larger one (or a
    // link to a device) fails the scan closed instead of being read whole.
    let mut warnings = crate::detect_ignore::EncodingWarnings {
        max_bytes: Some(MAX_READ_BYTES),
        ..Default::default()
    };
    let mut rules = ignore_rules(&root, &mut warnings)?;
    let wanted = |name: &str| {
        globs.is_none_or(|gs| {
            gs.iter()
                .any(|g| name.ends_with(g.strip_prefix('*').unwrap_or(g)))
        })
    };
    let mut hits = vec![];
    let mut dirs = vec![root.clone()];
    let mut seen_dirs = BTreeSet::new();
    while let Some(dir) = dirs.pop() {
        if !seen_dirs.insert(dir.clone()) {
            continue;
        }
        crate::inputs::listing(&dir);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries = entries.flatten().collect::<Vec<_>>();
        entries.sort_by_key(|e| e.file_name());
        let mut subdirs = vec![];
        for entry in entries {
            if crate::fsutil::entry_points_remote(&entry) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            let path = entry.path();
            if kind.is_dir() {
                if crate::detect_types::is_noise_dir(&name, Some(&dir))
                    || rules.predicate(&path, &mut warnings).unwrap_or(true)
                    || !probe_inside(&path, &root)
                {
                    continue;
                }
                subdirs.push(path);
                continue;
            }
            if !kind.is_file()
                || !wanted(&name)
                || crate::detect_types::is_sensitive(&path)
                || rules.predicate(&path, &mut warnings).unwrap_or(true)
                || !probe_inside(&path, &root)
            {
                continue;
            }
            let Some(text) = read_confined(&path) else {
                continue;
            };
            let Ok(rel) = path.strip_prefix(&root) else {
                continue;
            };
            let rel = norm_path(&rel.to_string_lossy());
            for (i, line) in text.split('\n').enumerate() {
                if pattern.is_match(line) {
                    hits.push((rel.clone(), i as u64 + 1, line.trim().to_string()));
                }
            }
        }
        // Depth first in name order: push in reverse so the first pops first.
        dirs.extend(subdirs.into_iter().rev());
    }
    Some(hits)
}

/// `cmd_callees`: the call sites out of `name`.
pub fn cmd_callees(graph: &TerseGraph, name: &str) -> Answer {
    let mut a = Answer::default();
    let node = match resolve_one(graph, name, &mut a) {
        Ok(n) => n,
        Err(code) => return a.done(code),
    };
    let source = field(node, "id");
    let mut rows = vec![];
    let mut seen = HashSet::new();
    for e in &graph.links {
        if !TerseGraph::relation_in(e, &CALL_RELATIONS) {
            continue;
        }
        let (callee_id, sites) = if TerseGraph::edge_src(e) == source {
            (TerseGraph::edge_tgt(e), edge_sites(e))
        } else if truthy(&e["reverse_call"]) && TerseGraph::edge_tgt(e) == source {
            // The source's own call into the kept edge's source was the
            // reverse-direction leg the undirected build dropped (Graphify
            // 0.9.130, #5966).
            let callee_id = TerseGraph::edge_src(e);
            let sites = graph.reverse_call_sites(e, &callee_id);
            (callee_id, sites)
        } else {
            continue;
        };
        let callee = graph.label_of(&callee_id);
        for (f, ln) in sites {
            let key = (f, ln, callee.clone());
            if seen.insert(key.clone()) {
                rows.push(key);
            }
        }
    }
    if rows.is_empty() {
        a.out(format!("no callees recorded for {}", field(node, "label")));
        return a.done(EXIT_OK);
    }
    sort_rows(&mut rows);
    for (f, ln, callee) in rows {
        a.out(format!("{}  {callee}", site_loc(&f, ln)));
    }
    a.done(EXIT_OK)
}

/// `cmd_chain`: the shortest call path from `from` to `to`, one hop per
/// line with the call site's text.
pub fn cmd_chain(graph: &TerseGraph, from: &str, to: &str) -> Answer {
    let mut a = Answer::default();
    let starts = resolve(graph, from);
    let goals = resolve(graph, to);
    if starts.is_empty() {
        let code = not_found(&mut a, from);
        return a.done(code);
    }
    if goals.is_empty() {
        let code = not_found(&mut a, to);
        return a.done(code);
    }
    let goal_ids: HashSet<String> = goals.iter().map(|n| field(n, "id")).collect();
    let start_ids: BTreeSet<String> = starts.iter().map(|n| field(n, "id")).collect();
    let mut adj: HashMap<String, Vec<(String, usize)>> = HashMap::new();
    for (i, e) in graph.links.iter().enumerate() {
        if TerseGraph::relation_in(e, &CALL_RELATIONS) {
            adj.entry(TerseGraph::edge_src(e))
                .or_default()
                .push((TerseGraph::edge_tgt(e), i));
            if truthy(&e["reverse_call"]) {
                // A mutual call keeps one stored edge; the dropped leg runs
                // the other way (Graphify 0.9.130, #5966).
                adj.entry(TerseGraph::edge_tgt(e))
                    .or_default()
                    .push((TerseGraph::edge_src(e), i));
            }
        }
    }
    for list in adj.values_mut() {
        // A stable sort by target, as upstream's `sorted(..., key=t[0])`.
        list.sort_by(|x, y| x.0.cmp(&y.0));
    }
    let mut prev: HashMap<String, (String, usize)> = HashMap::new();
    let mut queue = VecDeque::new();
    let mut seen = HashSet::new();
    for sid in &start_ids {
        seen.insert(sid.clone());
        queue.push_back(sid.clone());
    }
    let mut found = None;
    // The edge that closes a cycle back onto a start that is also a goal
    // (`chain f f` for a recursive f, or f -> g -> f): the start is already
    // seen, so the plain step below would never reach it again (Graphify
    // 0.9.129, #5948).
    let mut closing: Option<(String, usize)> = None;
    'search: while let Some(cur) = queue.pop_front() {
        if goal_ids.contains(&cur) && !start_ids.contains(&cur) {
            found = Some(cur);
            break;
        }
        for (next, edge) in adj.get(&cur).into_iter().flatten() {
            if start_ids.contains(next) && goal_ids.contains(next) {
                found = Some(next.clone());
                closing = Some((cur.clone(), *edge));
                break 'search;
            }
            if seen.insert(next.clone()) {
                prev.insert(next.clone(), (cur.clone(), *edge));
                queue.push_back(next.clone());
                if goal_ids.contains(next) {
                    found = Some(next.clone());
                    break 'search;
                }
            }
        }
    }
    let Some(found) = found else {
        a.out(format!("no call path from '{from}' to '{to}'"));
        return a.done(EXIT_OK);
    };
    // The traversed hops, keeping direction: a hop across a mutual-call
    // stamp runs opposite to the stored edge (Graphify 0.9.130, #5966).
    let mut hops: Vec<(String, String, usize)> = vec![];
    let mut cur = found.clone();
    if let Some((from_node, edge)) = closing {
        hops.push((from_node.clone(), found, edge));
        cur = from_node;
    }
    while let Some((parent, edge)) = prev.get(&cur) {
        hops.push((parent.clone(), cur.clone(), *edge));
        cur = parent.clone();
    }
    hops.reverse();
    for (from_id, to_id, i) in hops {
        let e = &graph.links[i];
        let src = graph.label_of(&from_id);
        let tgt = graph.label_of(&to_id);
        let mut f = field(e, "source_file");
        let mut ln = loc_to_int(&e["source_location"]);
        let stamp = &e["reverse_call"];
        if truthy(stamp)
            && from_id == TerseGraph::edge_tgt(e)
            && to_id == TerseGraph::edge_src(e)
            && let Some(stamp_file) = stamp["source_file"].as_str()
        {
            // A reverse hop shows the dropped leg's call site, not the kept
            // edge's (which describes the opposite call).
            f = stamp_file.to_string();
            ln = loc_to_int(&stamp["source_location"]);
        }
        let loc = match ln {
            Some(l) if l > 0 => format!("{f}:{l}"),
            _ if f.is_empty() => "?".to_string(),
            _ => f.clone(),
        };
        let text = graph.source_line(&f, ln);
        let tail = if text.is_empty() {
            String::new()
        } else {
            format!("  {text}")
        };
        a.out(format!("{loc}  {src} -> {tgt}{tail}"));
    }
    a.done(EXIT_OK)
}

/// A `/` path as `PurePosixPath` prints it: empty and `.` parts dropped,
/// a leading `/` kept, `.` for nothing.
fn posix_norm(path: &str) -> String {
    let parts: Vec<&str> = path
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    let lead = if path.starts_with('/') { "/" } else { "" };
    let joined = format!("{lead}{}", parts.join("/"));
    if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

/// `_module_file_ids` (Graphify 0.9.129, #5946): the nodes of the file a
/// dotted module name (`pkg.store`, `com.acme.Util`) names:
/// `pkg/store.<ext>` or the package's `pkg/store/__init__.<ext>`, matched
/// on whole path parts from the end of `source_file`.
fn module_file_ids(graph: &TerseGraph, target: &str) -> HashSet<String> {
    static MODULE_NAME: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*$").expect("module name pattern")
    });
    let mut ids = HashSet::new();
    if !MODULE_NAME.is_match(target) {
        return ids;
    }
    let module = target.replace('.', "/");
    for id in &graph.order {
        let sf = norm_path(&field(&graph.nodes[id], "source_file"));
        let p = posix_norm(&sf);
        let name = p.rsplit('/').next().unwrap_or("");
        let ext = suffix(&p);
        let mut stem = if ext.is_empty() {
            sf.clone()
        } else {
            p[..p.len() - ext.len()].to_string()
        };
        if &name[..name.len() - ext.len()] == "__init__" {
            stem = match p.rfind('/') {
                Some(0) => "/".to_string(),
                Some(i) => p[..i].to_string(),
                None => ".".to_string(),
            };
        }
        if stem == module || stem.ends_with(&format!("/{module}")) {
            ids.insert(id.clone());
        }
    }
    ids
}

/// `cmd_importers`: the files that import `target`. A node of a source
/// file matches by that file's name or stem (`store`, `store.py`,
/// `foo.test` for foo.test.ts), never by its own label, and a file named
/// exactly like the target wins over files that only have it as their stem;
/// a node with no source file (an external module) matches by label, any
/// node by id; failing all that, a dotted module name names its file
/// (Graphify 0.9.129, #5952 and #5946).
pub fn cmd_importers(graph: &TerseGraph, target: &str) -> Answer {
    let mut a = Answer::default();
    let bn = basename(target);
    let wanted: HashSet<String> = [target.to_string(), bn.clone(), stem_of(&bn).to_string()]
        .into_iter()
        .collect();
    let mut target_ids = HashSet::new();
    let mut exact_ids = HashSet::new();
    let mut stem_ids = HashSet::new();
    for id in &graph.order {
        let n = &graph.nodes[id];
        let label = field(n, "label");
        let sf = field(n, "source_file");
        if id == target {
            target_ids.insert(id.clone());
        } else if !sf.is_empty() {
            let bsf = basename(&sf);
            if bsf == bn {
                exact_ids.insert(id.clone());
            } else if stem_of(&bsf) == bn {
                stem_ids.insert(id.clone());
            }
        } else if wanted.contains(&label) || wanted.contains(stem_of(&label)) {
            target_ids.insert(id.clone());
        }
    }
    target_ids.extend(if exact_ids.is_empty() {
        stem_ids
    } else {
        exact_ids
    });
    if target_ids.is_empty() {
        target_ids = module_file_ids(graph, target);
    }
    if target_ids.is_empty() {
        a.err(format!("not found: no file or module matching '{target}'"));
        return a.done(EXIT_NOT_FOUND);
    }
    let mut rows: Vec<Site> = vec![];
    let mut seen = HashSet::new();
    for e in &graph.links {
        if !TerseGraph::relation_in(e, &IMPORT_RELATIONS)
            || !target_ids.contains(&TerseGraph::edge_tgt(e))
        {
            continue;
        }
        let importer = graph.node(&TerseGraph::edge_src(e));
        let mut imp_file = importer
            .map(|n| field(n, "source_file"))
            .unwrap_or_default();
        if imp_file.is_empty() {
            imp_file = field(e, "source_file");
        }
        for (f, ln) in edge_sites(e) {
            let ff = if f.is_empty() { imp_file.clone() } else { f };
            if seen.insert((ff.clone(), ln)) {
                rows.push((ff, ln));
            }
        }
    }
    if rows.is_empty() {
        a.out(format!("no importers recorded for '{target}'"));
        return a.done(EXIT_OK);
    }
    rows.sort_by(|x, y| (&x.0, x.1.unwrap_or(0)).cmp(&(&y.0, y.1.unwrap_or(0))));
    for (f, ln) in rows {
        a.out(site_loc(&f, ln));
    }
    a.done(EXIT_OK)
}

/// `cmd_tests`: the call sites into `name` that lie in test files.
/// Bound of the member expansion in [`cmd_tests`]: outer type, nested type,
/// its methods is two edges; eight leaves headroom without walking a
/// pathological graph forever (Graphify 0.9.132, #6183).
const MEMBER_EXPANSION_DEPTH: usize = 8;

pub fn cmd_tests(graph: &TerseGraph, name: &str) -> Answer {
    let mut a = Answer::default();
    // Like callers and callees, fail closed on an ambiguous name: merging
    // the tests of every same-named definition would report tests of
    // unrelated code (Graphify 0.9.129, #5943).
    let node = match resolve_one(graph, name, &mut a) {
        Ok(n) => n,
        Err(code) => return a.done(code),
    };
    let mut target_ids: HashSet<String> = HashSet::from([field(node, "id")]);
    // Tests exercise a type through its members far more often than through
    // the type node itself, so the targets grow by the members hung off the
    // node (`method`, and `contains` where a language emits membership that
    // way), walked transitively and bounded, as a nested class's method
    // hangs two edges away. A file node is never expanded: it `contains`
    // every symbol it declares (Graphify 0.9.132, #6183).
    if !crate::build_labels::is_file_node_label(&node["label"], &node["source_file"]) {
        let mut frontier: HashSet<String> = target_ids.clone();
        for _ in 0..MEMBER_EXPANSION_DEPTH {
            let mut next = HashSet::new();
            for src in &frontier {
                for &idx in graph.member_edges_by_src.get(src).into_iter().flatten() {
                    let tgt = TerseGraph::edge_tgt(&graph.links[idx]);
                    if !target_ids.contains(&tgt) {
                        next.insert(tgt);
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            target_ids.extend(next.iter().cloned());
            frontier = next;
        }
    }
    let mut rows = vec![];
    let mut seen = HashSet::new();
    for tid in &target_ids {
        for &idx in graph.call_edges_by_tgt.get(tid).into_iter().flatten() {
            let e = &graph.links[idx];
            if TerseGraph::edge_tgt(e) != *tid {
                continue;
            }
            let src = TerseGraph::edge_src(e);
            let caller = graph.node(&src);
            let caller_label = graph.label_of(&src);
            for (f, ln) in edge_sites(e) {
                let caller_file = if f.is_empty() {
                    caller.map(|n| field(n, "source_file")).unwrap_or_default()
                } else {
                    f
                };
                if !crate::paths::is_test_path(&caller_file) {
                    continue;
                }
                let key = (caller_file, ln, caller_label.clone());
                if seen.insert(key.clone()) {
                    rows.push(key);
                }
            }
        }
    }
    if rows.is_empty() {
        a.out(format!(
            "no tests found exercising {}",
            field(node, "label")
        ));
        return a.done(EXIT_OK);
    }
    sort_rows(&mut rows);
    for (f, ln, caller) in rows {
        a.out(format!("{}  {caller}", site_loc(&f, ln)));
    }
    a.done(EXIT_OK)
}

/// `cmd_outline`: the symbols of a file by line (prose nodes and the file
/// node itself left out).
pub fn cmd_outline(graph: &TerseGraph, target: &str) -> Answer {
    let mut a = Answer::default();
    let bn = basename(target);
    // The target names a file, so it matches each node's source file only,
    // never a symbol or heading named like it; a file named exactly like the
    // target wins, else the target is a stem (`config` -> config.py,
    // `foo.test` -> foo.test.ts) (Graphify 0.9.129, #5950).
    let mut exact: HashSet<String> = HashSet::new();
    let mut by_stem: HashSet<String> = HashSet::new();
    for n in graph.nodes() {
        let sf = field(n, "source_file");
        if sf.is_empty() {
            continue;
        }
        let bsf = basename(&sf);
        if bsf == bn {
            exact.insert(sf);
        } else if stem_of(&bsf) == bn {
            by_stem.insert(sf);
        }
    }
    let source_files = if exact.is_empty() { by_stem } else { exact };
    if source_files.is_empty() {
        a.err(format!("not found: no file matching '{target}'"));
        return a.done(EXIT_NOT_FOUND);
    }
    let mut rows: Vec<(u64, String, String)> = vec![];
    let mut seen = HashSet::new();
    for n in graph.nodes() {
        let sf = field(n, "source_file");
        if !source_files.contains(&sf) || non_symbol(n) {
            continue;
        }
        let label = field(n, "label");
        if label == basename(&sf) {
            continue;
        }
        if !seen.insert(field(n, "id")) {
            continue;
        }
        rows.push((loc_to_int(&n["source_location"]).unwrap_or(0), sf, label));
    }
    if rows.is_empty() {
        a.out(format!("no symbols recorded for '{target}'"));
    } else {
        rows.sort_by(|x, y| (&x.1, x.0, &x.2).cmp(&(&y.1, y.0, &y.2)));
        for (line, sf, label) in rows {
            a.out(format!("{}  {label}", site_loc(&sf, Some(line))));
        }
    }
    // A file that lost symbols to a syntax-error region is warned about, so
    // the outline is not read as whole (Graphify 0.9.132, #6182).
    let mut files = source_files.into_iter().collect::<Vec<_>>();
    files.sort();
    for sf in files {
        if let Some(note) = partial_note(graph, &sf) {
            a.err(note);
        }
    }
    a.done(EXIT_OK)
}

fn usage(cmd: &str) -> String {
    let rest = match cmd {
        "def" => "def NAME [--graph PATH]",
        "callers" => "callers NAME [--depth N] [--graph PATH]",
        "callees" => "callees NAME [--graph PATH]",
        "chain" => "chain FROM TO [--graph PATH]",
        "importers" => "importers FILE_OR_MODULE [--graph PATH]",
        "tests" => "tests NAME [--graph PATH]",
        "outline" => "outline FILE [--graph PATH]",
        _ => "",
    };
    format!("Usage: {} {rest}", crate::cli::program())
}

fn parse_depth(raw: &str, a: &mut Answer) -> Option<i64> {
    match raw.trim().parse::<i64>() {
        Ok(n) => Some(n),
        Err(_) => {
            a.err("error: --depth must be an integer");
            None
        }
    }
}

/// `dispatch_terse`: run terse command `cmd` with the arguments after it.
pub fn dispatch(cmd: &str, argv: &[String]) -> Answer {
    dispatch_with(cmd, argv, &scan_call_lines)
}

/// [`dispatch`] with the `callers` scan given.
pub fn dispatch_with(cmd: &str, argv: &[String], scan: Scanner) -> Answer {
    let mut a = Answer::default();
    let mut depth: i64 = 1;
    let mut args: Vec<String> = argv.to_vec();
    if cmd == "callers" {
        let mut rest = vec![];
        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            if arg == "--depth" && i + 1 < args.len() {
                let Some(d) = parse_depth(&args[i + 1], &mut a) else {
                    return a.done(1);
                };
                depth = d;
                i += 2;
            } else if let Some(raw) = arg.strip_prefix("--depth=") {
                let Some(d) = parse_depth(raw, &mut a) else {
                    return a.done(1);
                };
                depth = d;
                i += 1;
            } else {
                rest.push(arg.clone());
                i += 1;
            }
        }
        args = rest;
        if depth < 1 {
            a.err("error: --depth must be >= 1");
            return a.done(1);
        }
        depth = depth.min(MAX_CALLER_DEPTH as i64);
    }
    let mut graph_path = crate::paths::default_graph_json();
    let mut rest = vec![];
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--graph" && i + 1 < args.len() {
            graph_path = args[i + 1].clone();
            i += 2;
        } else if let Some(p) = arg.strip_prefix("--graph=") {
            graph_path = p.to_string();
            i += 1;
        } else {
            rest.push(arg.clone());
            i += 1;
        }
    }
    let need = if cmd == "chain" { 2 } else { 1 };
    let positionals: Vec<&String> = rest.iter().filter(|a| !a.starts_with('-')).collect();
    if positionals.len() < need {
        a.err(usage(cmd));
        return a.done(1);
    }
    let gp = crate::cli_state::resolve(&crate::cli::expand(&graph_path));
    let graph = match load_graph(&gp) {
        Ok(g) => g,
        Err(message) => {
            a.err(message);
            return a.done(1);
        }
    };
    let first = positionals[0].as_str();
    match cmd {
        "def" => cmd_def(&graph, first),
        "callers" => cmd_callers_with(&graph, first, depth as u64, scan),
        "callees" => cmd_callees(&graph, first),
        "chain" => cmd_chain(&graph, first, positionals[1]),
        "importers" => cmd_importers(&graph, first),
        "tests" => cmd_tests(&graph, first),
        "outline" => cmd_outline(&graph, first),
        _ => {
            a.err(format!("error: unknown terse command '{cmd}'"));
            a.done(1)
        }
    }
}
