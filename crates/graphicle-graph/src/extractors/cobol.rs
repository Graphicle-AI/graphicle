// Adapted from Graphify 0.9.128 (b2d70c5c), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/cobol.py
//! Port of graphify/extractors/cobol.py as of Graphify 0.9.69 (4139885a).
//!
//! Deterministic regex extraction for fixed- and free-format COBOL source,
//! including sequence-numbered fixed-format files (#3813) and both endpoints
//! of `PERFORM A THRU Z` (#3814).
use super::base::make_id;
use crate::{
    extract::per_file::PerFile,
    fsutil, io_compat, path_syntax, python_compat,
    resolver_registry::{Rec, append_edges, at, edge_record},
};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
    sync::LazyLock,
};

const NAME: &str = r"[A-Z0-9][A-Z0-9-]*";

static END_PROGRAM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bEND\s+PROGRAM\b").unwrap());
static PROGRAM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"(?i)\bPROGRAM-ID\s*\.\s*({NAME})")).unwrap());
static PARAGRAPH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"(?i)^({NAME})(?:\s+(SECTION))?\s*\.\s*$")).unwrap());
static PERFORM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)\bPERFORM\s+({NAME})(?:\s+(?:THRU|THROUGH)\s+({NAME}))?\b"
    ))
    .unwrap()
});
static COPY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)\bCOPY\s+(?:'([^']+)'|"([^"]+)"|({NAME}(?:\.[A-Z0-9-]+)?))"#
    ))
    .unwrap()
});
// Python: `CALL\s+(['"])([A-Z0-9-]+)\1` — the regex crate has no backreferences,
// so both quote styles are spelled out.
/// `_GO_TO` / `_GO_TO_WORDS` (Graphify 0.9.119): a `GO TO` statement, and
/// the words that follow it, separated by spaces or commas.
static GO_TO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bGO\s+TO\s+").unwrap());
static GO_TO_WORDS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"(?i)^{NAME}(?:[\s,]+{NAME})*")).unwrap());
/// `_go_to_targets`: a plain `GO TO A` has one target (the rest of the line
/// is the next statement); `GO TO A B C DEPENDING ON X` has each name before
/// DEPENDING, the section of a qualified `A OF SEC` left out.
fn go_to_targets(words: &[&str]) -> Vec<String> {
    let Some(depending) = words.iter().position(|w| *w == "DEPENDING") else {
        return words.iter().take(1).map(|w| w.to_string()).collect();
    };
    let mut targets = vec![];
    let mut skip = false;
    for word in &words[..depending] {
        if skip {
            skip = false;
        } else if matches!(*word, "OF" | "IN") {
            skip = true;
        } else {
            targets.push(word.to_string());
        }
    }
    targets
}
static CALL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)\bCALL\s+(?:'([A-Z0-9-]+)'|"([A-Z0-9-]+)")"#).unwrap());
static DATA_ITEM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)^\s*(?:0[1-9]|[1-4][0-9]|66|77|88)\s+({NAME})\b"
    ))
    .unwrap()
});
static FREE_FORMAT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)>>\s*SOURCE\s+FORMAT\s+(?:IS\s+)?FREE").unwrap());
// Six blank columns or a six-digit sequence number, then a valid indicator:
// space (code), `*`/`/` (comment), `-` (continuation) or `D` (debug).
static FIXED_MARKER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?: {6}|\d{6})[ *\-/dD]").unwrap());
static STRING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"'[^']*'|"[^"]*""#).unwrap());
static QUOTED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"'(?:''|[^'])*'|"(?:""|[^"])*""#).unwrap());
static EXEC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bEXEC\s+(SQL|CICS)\b").unwrap());
/// `_STATEMENT` (Graphify 0.9.121): a line that begins with a statement
/// verb, a whole word (`OPEN-FILES.` is a name, not an OPEN statement). Only
/// procedure code has these; a data description begins with a level number.
static STATEMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:ACCEPT|ADD|ALLOCATE|ALTER|CALL|CANCEL|CLOSE|COMMIT|COMPUTE|CONTINUE",
        r"|DELETE|DISPLAY|DIVIDE|ENTRY|EVALUATE|EXIT|FREE|GENERATE|GO|GOBACK|IF",
        r"|INITIALIZE|INITIATE|INSPECT|INVOKE|JSON|MERGE|MOVE|MULTIPLY",
        r"|NEXT\s+SENTENCE|OPEN|PERFORM|RAISE|READ|RELEASE|RESUME|RETURN|REWRITE",
        r"|ROLLBACK|SEARCH|SET|SORT|START|STOP|STRING|SUBTRACT|SUPPRESS|TERMINATE",
        r"|UNLOCK|UNSTRING|VALIDATE|WRITE|XML)(?:$|[^A-Z0-9-])"
    ))
    .unwrap()
});
/// `_SQL_DECLARATION`: what an EXEC SQL block does that is a declaration, not
/// a statement to run; these stand in the DATA DIVISION as well.
static SQL_DECLARATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:INCLUDE|DECLARE|BEGIN\s+DECLARE|END\s+DECLARE)\b").unwrap());

const NOT_PARAGRAPHS: &[&str] = &[
    "IDENTIFICATION",
    "ENVIRONMENT",
    "DATA",
    "PROCEDURE",
    "FILE",
    "WORKING-STORAGE",
    "LOCAL-STORAGE",
    "LINKAGE",
    "CONFIGURATION",
    "INPUT-OUTPUT",
    "STOP",
    "EXIT",
    "GOBACK",
    "CONTINUE",
    "DISPLAY",
    "MOVE",
    "COMPUTE",
    "ADD",
    "SUBTRACT",
    "MULTIPLY",
    "DIVIDE",
    "PERFORM",
    "COPY",
    "CALL",
    "IF",
    "ELSE",
    "END-IF",
    "END-PERFORM",
    "END-EXEC",
];
const PERFORM_MODIFIERS: &[&str] = &["UNTIL", "VARYING", "TIMES", "WITH", "TEST", "FOREVER"];

/// Logical COBOL lines with fixed-format continuations joined.
fn code_lines(source: &str) -> Vec<(usize, String)> {
    let physical: Vec<&str> = fsutil::split_lines(source).collect();
    let forced_free = FREE_FORMAT.is_match(source);
    let fixed_markers = physical
        .iter()
        .filter(|line| !line.trim().is_empty())
        .filter(|line| FIXED_MARKER.is_match(line))
        .count();
    let nonempty = physical
        .iter()
        .filter(|line| !line.trim().is_empty())
        .count();
    let free = forced_free || fixed_markers < (nonempty / 2).max(1);

    let mut logical: Vec<(usize, String)> = Vec::new();
    for (index, line) in physical.iter().enumerate() {
        let number = index + 1;
        if free {
            let code = line.split_once("*>").map_or(*line, |(head, _)| head);
            let code = code.trim_end();
            if code.trim().is_empty() || code.trim_start().starts_with(">>") {
                continue;
            }
            logical.push((number, code.to_owned()));
            continue;
        }

        let chars: Vec<char> = line.chars().collect();
        if chars.len() < 7 {
            continue;
        }
        let indicator = chars[6];
        if indicator == '*' || indicator == '/' {
            continue;
        }
        let body: String = chars[7..chars.len().min(72)].iter().collect();
        let code = body
            .split_once("*>")
            .map_or(body.as_str(), |(head, _)| head);
        let code = code.trim_end();
        if code.trim().is_empty() {
            continue;
        }
        if indicator == '-' && !logical.is_empty() {
            let (prior_number, prior) = logical.pop().unwrap();
            let prior = prior.trim_end();
            let joiner = if prior.ends_with('-') { "" } else { " " };
            logical.push((
                prior_number,
                format!("{prior}{joiner}{}", code.trim_start()),
            ));
        } else {
            logical.push((number, code.to_owned()));
        }
    }
    logical
}

fn mask_strings(code: &str) -> String {
    STRING
        .replace_all(code, |captures: &regex::Captures<'_>| {
            " ".repeat(captures[0].chars().count())
        })
        .into_owned()
}

/// `_procedure_copybook_start` (Graphify 0.9.121): the line where the
/// procedure code of a headerless copybook begins. Such a copybook is pasted
/// into the PROCEDURE DIVISION of the program that copies it, so it has
/// paragraphs and statements but no header; read by the header alone, every
/// paragraph and PERFORM in it was lost.
///
/// The line of the first paragraph or section header, only when the file has
/// neither a PROGRAM-ID nor a PROCEDURE DIVISION header and a statement
/// follows that header (a data copybook can have a lone `SPACES.` line). An
/// EXEC block after the header counts as a statement, except an EXEC SQL
/// declaration (INCLUDE, DECLARE).
fn procedure_copybook_start(lines: &[(usize, String)]) -> Option<usize> {
    let mut start = None;
    let mut has_statement = false;
    let mut in_exec = false;
    // Inside an EXEC SQL block whose first word, on a later line, has not
    // been read yet: it decides what the block is.
    let mut sql_undecided = false;
    for (line, code) in lines {
        // Quoted text is blanked: a VALUE can read `'EXEC SQL COMMIT'`.
        let masked = mask_strings(&code.to_uppercase());
        let upper = masked.trim();
        if in_exec {
            if sql_undecided && !upper.is_empty() {
                sql_undecided = false;
                if start.is_some() && !SQL_DECLARATION.is_match(upper) {
                    has_statement = true;
                }
            }
            if upper.contains("END-EXEC") {
                in_exec = false;
                sql_undecided = false;
            }
            continue;
        }
        if PROGRAM.is_match(upper) || upper.contains("PROCEDURE DIVISION") {
            return None;
        }
        if let Some(embedded) = EXEC.captures(upper) {
            if !upper.contains("END-EXEC") {
                in_exec = true;
            }
            let rest = upper[embedded.get(0).unwrap().end()..].trim();
            let sql = &embedded[1] == "SQL";
            if sql && rest.is_empty() {
                sql_undecided = in_exec;
            } else if start.is_some() && !(sql && SQL_DECLARATION.is_match(rest)) {
                // An embedded statement is procedure code once a paragraph
                // has begun.
                has_statement = true;
            }
            continue;
        }
        if start.is_none() {
            if let Some(header) = PARAGRAPH.captures(upper)
                && !NOT_PARAGRAPHS.contains(&&header[1])
            {
                start = Some(*line);
            }
        } else if STATEMENT.is_match(upper) {
            has_statement = true;
        }
    }
    start.filter(|_| has_statement)
}

/// Whether byte `offset` lies inside a COBOL quoted literal.
fn starts_inside_string(code: &str, offset: usize) -> bool {
    QUOTED
        .find_iter(code)
        .any(|found| found.start() <= offset && offset < found.end())
}

struct Extractor {
    source_file: String,
    nodes: Vec<Value>,
    edges: Vec<Value>,
    raw_calls: Vec<Value>,
    seen_ids: HashSet<String>,
    seen_edges: HashSet<(String, String, String)>,
}

impl Extractor {
    fn add_node(
        &mut self,
        nid: &str,
        label: &str,
        line: usize,
        kind: &str,
        callable_node: bool,
    ) -> String {
        if self.seen_ids.insert(nid.to_owned()) {
            let mut item = Map::new();
            item.insert("id".into(), json!(nid));
            item.insert("label".into(), json!(label));
            item.insert("file_type".into(), json!("code"));
            item.insert("source_location".into(), json!(format!("L{line}")));
            item.insert(
                "metadata".into(),
                json!({"language": "cobol", "kind": kind}),
            );
            item.insert("source_file".into(), json!(self.source_file));
            if callable_node {
                item.insert("_callable".into(), Value::Bool(true));
            }
            self.nodes.push(Value::Object(item));
        }
        nid.to_owned()
    }

    fn add_edge(
        &mut self,
        source_id: &str,
        target_id: &str,
        relation: &str,
        line: usize,
        target_file: Option<&str>,
        context: Option<&str>,
    ) {
        if source_id.is_empty() || target_id.is_empty() || source_id == target_id {
            return;
        }
        let key = (
            source_id.to_owned(),
            target_id.to_owned(),
            relation.to_owned(),
        );
        if !self.seen_edges.insert(key) {
            return;
        }
        let mut edge = Map::new();
        edge.insert("source".into(), json!(source_id));
        edge.insert("target".into(), json!(target_id));
        edge.insert("relation".into(), json!(relation));
        edge.insert("confidence".into(), json!("EXTRACTED"));
        edge.insert("source_file".into(), json!(self.source_file));
        edge.insert("source_location".into(), json!(format!("L{line}")));
        edge.insert("weight".into(), json!(1.0));
        if let Some(target_file) = target_file {
            edge.insert("target_file".into(), json!(target_file));
        }
        if let Some(context) = context {
            edge.insert("context".into(), json!(context));
        }
        self.edges.push(Value::Object(edge));
    }
}

pub fn extract_cobol(path: &Path) -> Value {
    let source = match super::base::read_source_text(path, true) {
        Ok(source) => source,
        Err(error) => {
            return json!({"nodes":[],"edges":[],"error":io_compat::read_error(&error,path)});
        }
    };

    let source_file = fsutil::path_string(path);
    let file_id = make_id([source_file.as_str()]);
    let file_name = {
        let parts = path_syntax::posix_parts(&source_file);
        path_syntax::posix_name(&parts).to_owned()
    };
    let mut ex = Extractor {
        source_file,
        nodes: vec![],
        edges: vec![],
        raw_calls: vec![],
        seen_ids: HashSet::new(),
        seen_edges: HashSet::new(),
    };

    ex.add_node(&file_id, &file_name, 1, "file", false);

    let lines = code_lines(&source);
    let mut current_program = file_id.clone();
    let mut current_scope = file_id.clone();
    let mut in_procedure = false;
    let mut in_exec = false;
    let mut paragraphs: HashMap<(String, String), String> = HashMap::new();
    let mut pending_performs: Vec<(String, String, String, usize)> = Vec::new();
    let mut pending_go_tos: Vec<(String, String, String, usize)> = Vec::new();
    // Each PROGRAM-ID pushes the program it is nested under and END PROGRAM
    // pops back to it, so code after a contained program's end belongs to
    // the enclosing one again (Graphify 0.9.97).
    let mut program_stack: Vec<String> = Vec::new();
    // Per program: its paragraphs and sections in written order, each with
    // whether it is a section. `PERFORM A THRU Z` runs everything from A to
    // Z in that order (Graphify 0.9.121).
    let mut procedure_order: HashMap<String, Vec<(String, bool)>> = HashMap::new();
    let mut pending_ranges: Vec<(String, String, String, String, usize)> = Vec::new();
    let procedure_start = procedure_copybook_start(&lines);

    for (line, code) in &lines {
        let line = *line;
        let upper = code.to_uppercase().trim().to_owned();

        if in_exec {
            if upper.contains("END-EXEC") {
                in_exec = false;
            }
            continue;
        }
        if EXEC.is_match(&upper) {
            if !upper.contains("END-EXEC") {
                in_exec = true;
            }
            continue;
        }

        if END_PROGRAM.is_match(&upper) {
            if let Some(outer) = program_stack.pop() {
                current_program = outer;
                current_scope = current_program.clone();
                in_procedure = true;
            }
            continue;
        }
        if let Some(program) = PROGRAM.captures(&upper) {
            program_stack.push(current_program.clone());
            let name = program[1].to_uppercase();
            let nid = make_id([file_id.as_str(), "program", name.to_lowercase().as_str()]);
            current_program = ex.add_node(&nid, &name, line, "program", true);
            ex.add_edge(
                &file_id.clone(),
                &current_program.clone(),
                "contains",
                line,
                None,
                None,
            );
            current_scope = current_program.clone();
            in_procedure = false;
            continue;
        }

        if let Some(copy) = COPY.captures(code) {
            let written = (1..=3)
                .filter_map(|group| copy.get(group))
                .map(|group| group.as_str())
                .find(|group| !group.is_empty())
                .unwrap_or("");
            let copy_name = written.trim_end_matches('.');
            let copy_parts = path_syntax::posix_parts(copy_name);
            let copy_file = path_syntax::posix_name(&copy_parts).to_owned();
            let copy_path = if path_syntax::suffix(&copy_file).is_empty() {
                format!("{copy_name}.cpy")
            } else {
                copy_name.to_owned()
            };
            let target = path.parent().unwrap_or(Path::new("")).join(&copy_path);
            let target = fsutil::path_string(&target);
            let stem = &copy_file[..copy_file.len() - path_syntax::suffix(&copy_file).len()];
            let reference_id = make_id([
                current_program.as_str(),
                "copybook",
                copy_name.to_lowercase().as_str(),
            ]);
            let reference_id = ex.add_node(
                &reference_id,
                &stem.to_uppercase(),
                line,
                "copybook_reference",
                false,
            );
            ex.add_edge(
                &current_program.clone(),
                &reference_id,
                "contains",
                line,
                None,
                None,
            );
            let target_id = make_id([target.as_str()]);
            ex.add_edge(
                &current_program.clone(),
                &target_id,
                "imports_from",
                line,
                Some(&target),
                None,
            );
        }

        if upper.contains("PROCEDURE DIVISION") {
            in_procedure = true;
            current_scope = current_program.clone();
            continue;
        }

        if procedure_start.is_some_and(|start| line >= start) {
            in_procedure = true;
        }

        if !in_procedure {
            if let Some(item) = DATA_ITEM.captures(&upper) {
                let name = item[1].to_uppercase();
                if name != "FILLER" {
                    let item_id = make_id([
                        current_program.as_str(),
                        "data",
                        name.to_lowercase().as_str(),
                    ]);
                    let item_id = ex.add_node(&item_id, &name, line, "data_item", false);
                    ex.add_edge(
                        &current_program.clone(),
                        &item_id,
                        "contains",
                        line,
                        None,
                        None,
                    );
                }
            }
            continue;
        }

        if let Some(paragraph) = PARAGRAPH.captures(&upper)
            && !NOT_PARAGRAPHS.contains(&&paragraph[1])
        {
            let name = paragraph[1].to_uppercase();
            let key = (current_program.clone(), name.to_lowercase());
            let paragraph_id = match paragraphs.get(&key) {
                Some(existing) => existing.clone(),
                None => {
                    let nid = make_id([
                        current_program.as_str(),
                        "paragraph",
                        name.to_lowercase().as_str(),
                    ]);
                    let kind = if paragraph.get(2).is_some() {
                        "section"
                    } else {
                        "paragraph"
                    };
                    let nid = ex.add_node(&nid, &name, line, kind, true);
                    paragraphs.insert(key, nid.clone());
                    procedure_order
                        .entry(current_program.clone())
                        .or_default()
                        .push((nid.clone(), paragraph.get(2).is_some()));
                    ex.add_edge(&current_program.clone(), &nid, "contains", line, None, None);
                    nid
                }
            };
            current_scope = paragraph_id;
            continue;
        }

        let masked = mask_strings(&upper);
        for found in PERFORM.captures_iter(&masked) {
            // `PERFORM A THRU Z` performs both endpoints of the range.
            for group in [found.get(1), found.get(2)].into_iter().flatten() {
                let name = group.as_str().to_uppercase();
                if !PERFORM_MODIFIERS.contains(&name.as_str()) {
                    pending_performs.push((
                        current_scope.clone(),
                        current_program.clone(),
                        name,
                        line,
                    ));
                }
            }
            // The paragraphs between the two ends are linked once the whole
            // program has been read, since that needs their source order.
            if let (Some(first), Some(last)) = (found.get(1), found.get(2)) {
                let (first, last) = (first.as_str().to_uppercase(), last.as_str().to_uppercase());
                if !PERFORM_MODIFIERS.contains(&first.as_str())
                    && !PERFORM_MODIFIERS.contains(&last.as_str())
                {
                    pending_ranges.push((
                        current_scope.clone(),
                        current_program.clone(),
                        first,
                        last,
                        line,
                    ));
                }
            }
        }

        // `GO TO X` transfers control to paragraph X: without an edge, a
        // paragraph reached only by a jump looks like dead code (Graphify
        // 0.9.119). Each statement's words run to the next GO TO.
        let jumps = GO_TO.find_iter(&masked).collect::<Vec<_>>();
        for (index, jump) in jumps.iter().enumerate() {
            let end = jumps
                .get(index + 1)
                .map_or(masked.len(), |next| next.start());
            let Some(words) = GO_TO_WORDS.find(&masked[jump.end()..end]) else {
                continue;
            };
            let words = words
                .as_str()
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|w| !w.is_empty())
                .collect::<Vec<_>>();
            for name in go_to_targets(&words) {
                pending_go_tos.push((current_scope.clone(), current_program.clone(), name, line));
            }
        }

        for found in CALL.captures_iter(&upper) {
            let whole = found.get(0).unwrap();
            if starts_inside_string(&upper, whole.start()) {
                continue;
            }
            let callee = found
                .get(1)
                .or_else(|| found.get(2))
                .map(|group| group.as_str().to_uppercase())
                .unwrap_or_default();
            ex.raw_calls.push(json!({
                "caller_nid": current_scope,
                "callee": callee,
                "language": "cobol",
                "source_file": ex.source_file,
                "source_location": format!("L{line}"),
            }));
        }
    }

    for (caller_id, program_id, name, line) in pending_performs {
        if let Some(target_id) = paragraphs.get(&(program_id, name.to_lowercase())) {
            let target_id = target_id.clone();
            ex.add_edge(&caller_id, &target_id, "calls", line, None, None);
        } else {
            // Not a paragraph of this file. It may be one of a copybook the
            // program copies, or of the program that copies this copybook:
            // resolve_cobol_copybook_performs decides once every file is
            // read (Graphify 0.9.121).
            ex.raw_calls.push(json!({
                "caller_nid": caller_id,
                "callee": name,
                "language": "cobol",
                "cobol_perform": true,
                "source_file": ex.source_file,
                "source_location": format!("L{line}"),
            }));
        }
    }
    // After the PERFORMs: a paragraph that both performs and jumps to one
    // target keeps its plain PERFORM edge (one edge per pair).
    for (caller_id, program_id, name, line) in pending_go_tos {
        if let Some(target_id) = paragraphs.get(&(program_id, name.to_lowercase())) {
            let target_id = target_id.clone();
            ex.add_edge(&caller_id, &target_id, "calls", line, None, Some("go_to"));
        }
    }
    // `PERFORM A THRU Z` also runs every paragraph written between A and Z
    // (Graphify 0.9.121). Linked only when both ends are paragraphs of this
    // program and Z is written after A; otherwise only the two endpoint
    // edges above stand.
    for (caller_id, program_id, first, last, line) in pending_ranges {
        let (Some(start_id), Some(end_id)) = (
            paragraphs.get(&(program_id.clone(), first.to_lowercase())),
            paragraphs.get(&(program_id.clone(), last.to_lowercase())),
        ) else {
            continue;
        };
        let order = procedure_order
            .get(&program_id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let position = |id: &str| order.iter().position(|(nid, _)| nid == id);
        let (Some(start), Some(mut end)) = (position(start_id), position(end_id)) else {
            continue;
        };
        if end <= start {
            continue;
        }
        // A range that ends on a section runs to the end of that section.
        if order[end].1 {
            while end + 1 < order.len() && !order[end + 1].1 {
                end += 1;
            }
        }
        // The end of the range already has its endpoint edge.
        let targets = order[start + 1..=end]
            .iter()
            .map(|(nid, _)| nid.clone())
            .collect::<Vec<_>>();
        for target_id in targets {
            ex.add_edge(
                &caller_id,
                &target_id,
                "calls",
                line,
                None,
                Some("perform_range"),
            );
        }
    }

    let seen_ids = &ex.seen_ids;
    let clean_edges: Vec<Value> = ex
        .edges
        .iter()
        .filter(|edge| {
            let source = edge["source"].as_str().unwrap_or("");
            let target = edge["target"].as_str().unwrap_or("");
            seen_ids.contains(source)
                && (seen_ids.contains(target) || edge["relation"] == "imports_from")
        })
        .cloned()
        .collect();
    json!({"nodes": ex.nodes, "edges": clean_edges, "raw_calls": ex.raw_calls})
}

/// `resolve_cobol_copybook_performs` (Graphify 0.9.121): link a PERFORM to a
/// paragraph in another file of the same program.
///
/// The compiler pastes every copybook into the program that copies it, so
/// one program is spread over several files. The extractor leaves each
/// PERFORM it cannot resolve in its own file in `raw_calls`
/// (`cobol_perform`). A program's files are the program itself and every
/// copybook reached from it through `imports_from` edges. A PERFORM is
/// linked only to a paragraph of those files, and only when exactly one of
/// them has a paragraph of that name. Nothing is matched by name across
/// programs.
pub fn resolve_cobol_copybook_performs(per: &[Value], nodes: &[Value], edges: &mut Vec<Value>) {
    resolve_cobol_copybook_performs_any(per, nodes, edges);
}

/// [`resolve_cobol_copybook_performs`] over the per-file results and the
/// edges in either form.
pub fn resolve_cobol_copybook_performs_any<P: PerFile, E: Rec>(
    per: &[P],
    nodes: &[Value],
    edges: &mut Vec<E>,
) {
    let mut cobol: HashMap<String, String> = HashMap::new();
    for node in nodes {
        let Some(metadata) = node.get("metadata").and_then(Value::as_object) else {
            continue;
        };
        if metadata.get("language").and_then(Value::as_str) != Some("cobol") {
            continue;
        }
        let Some(id) = node
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        let kind = metadata
            .get("kind")
            .map(python_compat::string)
            .unwrap_or_default();
        cobol.insert(id.to_owned(), kind);
    }
    let kind_of = |id: &str| cobol.get(id).map(String::as_str);
    // A paragraph belongs to the program or, in a copybook, to the file that
    // contains it. A program's copybooks hang off the program node, a
    // copybook's own off its file node.
    let mut owner: HashMap<String, String> = HashMap::new();
    let mut copied: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut existing: HashSet<(String, String)> = HashSet::new();
    for edge in edges.iter() {
        let (Some(source), Some(target)) =
            (at(edge, "source").as_str(), at(edge, "target").as_str())
        else {
            continue;
        };
        let relation = at(edge, "relation").as_str();
        if relation == Some("calls") {
            existing.insert((source.to_owned(), target.to_owned()));
        } else if !cobol.contains_key(source) {
            continue;
        } else if relation == Some("contains")
            && matches!(kind_of(target), Some("paragraph" | "section"))
        {
            owner.insert(target.to_owned(), source.to_owned());
        } else if relation == Some("imports_from") && kind_of(target) == Some("file") {
            copied
                .entry(source.to_owned())
                .or_default()
                .insert(target.to_owned());
        }
    }
    let mut labels: HashMap<&str, String> = HashMap::new();
    for node in nodes {
        if let Some(id) = node.get("id").and_then(Value::as_str)
            && owner.contains_key(id)
        {
            let label = node
                .get("label")
                .map(python_compat::string)
                .unwrap_or_default();
            labels.insert(id, label.to_uppercase());
        }
    }
    let mut paragraphs: HashMap<&str, HashMap<String, Vec<&str>>> = HashMap::new();
    for (paragraph_id, scope) in &owner {
        let label = labels
            .get(paragraph_id.as_str())
            .cloned()
            .unwrap_or_default();
        paragraphs
            .entry(scope.as_str())
            .or_default()
            .entry(label)
            .or_default()
            .push(paragraph_id.as_str());
    }
    let files_of = |root: &str| -> BTreeSet<String> {
        let mut seen = BTreeSet::from([root.to_owned()]);
        let mut stack = vec![root.to_owned()];
        while let Some(next) = stack.pop() {
            for copybook in copied.get(&next).into_iter().flatten() {
                if seen.insert(copybook.clone()) {
                    stack.push(copybook.clone());
                }
            }
        }
        seen
    };
    let mut program_ids = cobol
        .iter()
        .filter(|(_, kind)| *kind == "program")
        .map(|(id, _)| id.as_str())
        .collect::<Vec<_>>();
    program_ids.sort_unstable();
    let programs = program_ids.into_iter().map(&files_of).collect::<Vec<_>>();
    let mut added: Vec<E> = vec![];
    for call in per.iter().flat_map(|r| r.raw_calls().into_iter().flatten()) {
        if !call
            .rec_get("cobol_perform")
            .is_some_and(crate::build::truthy)
        {
            continue;
        }
        let Some(caller) = at(call, "caller_nid").as_str() else {
            continue;
        };
        let name = call
            .rec_get("callee")
            .map(python_compat::string)
            .unwrap_or_default()
            .to_uppercase();
        if name.is_empty() {
            continue;
        }
        let scope = owner.get(caller).map_or(caller, String::as_str);
        let mut units = programs
            .iter()
            .filter(|files| files.contains(scope))
            .cloned()
            .collect::<Vec<_>>();
        if units.is_empty() && kind_of(scope) == Some("file") {
            // A copybook no program in the corpus copies still has its own
            // copybooks.
            units.push(files_of(scope));
        }
        for files in units {
            let mut candidates = files
                .iter()
                .filter(|other| other.as_str() != scope)
                .flat_map(|other| {
                    paragraphs
                        .get(other.as_str())
                        .and_then(|by_name| by_name.get(&name))
                        .into_iter()
                        .flatten()
                        .copied()
                })
                .collect::<Vec<_>>();
            candidates.sort_unstable();
            if candidates.len() != 1 || candidates[0] == caller {
                continue;
            }
            if !existing.insert((caller.to_owned(), candidates[0].to_owned())) {
                continue;
            }
            added.push(edge_record(json!({
                "source": caller,
                "target": candidates[0],
                "relation": "calls",
                "context": "copybook_perform",
                "confidence": "EXTRACTED",
                "confidence_score": 1.0,
                "source_file": call.rec_get("source_file").cloned().unwrap_or(json!("")),
                "source_location": at(call, "source_location"),
                "weight": 1.0,
            })));
        }
    }
    append_edges(edges, added);
}
