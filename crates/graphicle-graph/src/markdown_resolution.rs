// Adapted from Graphify 0.9.131 (05849b4d), Apache-2.0; see NOTICE.md.
// Upstream: graphify/markdown_resolution.py
//! Port of graphify/markdown_resolution.py; emits only uniquely supported references.
//!
//! The pass reads the edges and the per-file raw calls in whichever form
//! assembly holds them ([`Rec`], [`PerFile`]), so neither list converts for
//! it; the JSON forms give what they always gave.
use crate::{
    extract::per_file::PerFile,
    extractors::base::LANGUAGE_BUILTIN_GLOBALS,
    python_compat,
    resolver_registry::{Rec, append_edges, at, edge_record},
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub const MARKDOWN_MENTION_SUFFIXES: &[&str] = &[".md", ".mdx", ".qmd", ".skill"];
pub const CONTAINMENT_RELATIONS: &[&str] = &["contains", "method"];
type Labels = HashMap<String, Vec<String>>;
pub type Parents = HashMap<String, HashSet<String>>;

fn text(node: &Value, field: &str) -> String {
    node.get(field)
        .map(python_compat::string)
        .unwrap_or_default()
}
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}
pub fn symbol_label(node: &Value) -> String {
    text(node, "label")
        .trim_matches(['(', ')'])
        .trim_start_matches('.')
        .into()
}
pub fn is_file_node(node: &Value) -> bool {
    let source = text(node, "source_file");
    !source.is_empty() && text(node, "label") == source.rsplit('/').next().unwrap_or("")
}
pub fn posix(path: &str) -> String {
    path.replace('\\', "/")
}

fn normpath(path: &str) -> String {
    let mut parts = Vec::<String>::new();
    for part in crate::path_syntax::posix_parts(path) {
        if part == ".." {
            if parts
                .last()
                .is_some_and(|p| !["..", "/", "//"].contains(&p.as_str()))
            {
                parts.pop();
            } else if parts
                .first()
                .is_none_or(|p| !["/", "//"].contains(&p.as_str()))
            {
                parts.push(part);
            }
        } else {
            parts.push(part);
        }
    }
    crate::path_syntax::posix_join(&parts)
}
pub fn match_cited_file(
    cited: &str,
    doc_file: &str,
    source_files: &HashSet<String>,
) -> Option<String> {
    let cited = posix(cited);
    let head = doc_file.rfind('/').map_or("", |i| &doc_file[..i + 1]);
    let dir = if head.chars().all(|c| c == '/') {
        head
    } else {
        head.trim_end_matches('/')
    };
    let joined = if cited.starts_with('/') || dir.is_empty() {
        cited.clone()
    } else {
        format!("{dir}{}{cited}", if dir.ends_with('/') { "" } else { "/" })
    };
    let relative = posix(&normpath(&joined));
    if source_files.contains(&relative) {
        return Some(relative);
    }
    if cited.starts_with("./") || cited.starts_with("../") {
        return None;
    }
    if source_files.contains(&cited) {
        return Some(cited);
    }
    let mut stripped = cited.as_str();
    while let Some(rest) = stripped
        .strip_prefix("./")
        .or_else(|| stripped.strip_prefix("../"))
    {
        stripped = rest;
    }
    let suffix = format!("/{stripped}");
    let mut matches = source_files
        .iter()
        .filter(|sf| sf.as_str() == stripped || sf.ends_with(&suffix));
    let first = matches.next()?;
    matches.next().is_none().then(|| first.clone())
}
/// `_CAMEL_CASE_RE`, `_is_prose_like_label`: a bare label with no `_` and no
/// lowercase-then-uppercase pair reads as prose (`token`, `raw`), so a bare
/// free-function mention of it needs evidence (Graphify 0.9.105, #4804).
pub fn is_prose_like_label(label: &str) -> bool {
    let chars: Vec<char> = label.chars().collect();
    !label.contains('_')
        && !chars
            .windows(2)
            .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase())
}
/// `_PASCAL_EXPORT_SUFFIXES`: languages that export PascalCase names.
const PASCAL_EXPORT_SUFFIXES: &[&str] = &[
    ".go", ".cs", ".vb", ".swift", ".scala", ".pas", ".dpr", ".lpr", ".ps1", ".psm1",
];
fn is_pascal_case_export_language(source_file: &str) -> bool {
    PASCAL_EXPORT_SUFFIXES.contains(&splitext_suffix(&posix(source_file)).to_lowercase().as_str())
}
/// `os.path.splitext(path)[1]`: the last dot of the last segment, unless the
/// segment is only leading dots before it.
fn splitext_suffix(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rfind('.')
        .filter(|&at| name[..at].chars().any(|c| c != '.'))
        .map_or("", |at| &name[at..])
}
/// `os.path.isabs` for the POSIX spellings the corpus holds, and a native
/// absolute path.
fn is_abs(path: &str) -> bool {
    path.starts_with('/') || std::path::Path::new(path).is_absolute()
}
/// `os.path.dirname` of a POSIX path.
fn dirname(path: &str) -> &str {
    let head = path.rfind('/').map_or("", |i| &path[..i + 1]);
    if head.chars().all(|c| c == '/') {
        head
    } else {
        head.trim_end_matches('/')
    }
}
/// `os.path.normpath(os.path.join(dir, cited))`, POSIX.
fn join_norm(dir: &str, cited: &str) -> String {
    let joined = if cited.starts_with('/') || dir.is_empty() {
        cited.to_owned()
    } else {
        format!("{dir}{}{cited}", if dir.ends_with('/') { "" } else { "/" })
    };
    posix(&normpath(&joined))
}
/// `os.path.relpath(path, start)` over POSIX strings: both made absolute
/// against the working directory; `None` when no relative form exists (a
/// Windows path on another drive).
fn relpath(path: &str, start: &str) -> Option<String> {
    let absolute = |p: &str| -> String {
        if is_abs(p) {
            posix(&normpath(p))
        } else {
            let cwd = posix(&crate::fsutil::path_string(
                &std::env::current_dir().unwrap_or_default(),
            ));
            join_norm(&cwd, p)
        }
    };
    let (a, b) = (absolute(path), absolute(start));
    let drive = |p: &str| p.split('/').next().unwrap_or("").to_lowercase();
    if drive(&a) != drive(&b) {
        return None;
    }
    let parts = |p: &str| -> Vec<String> {
        p.split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let (a, b) = (parts(&a), parts(&b));
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut out = vec!["..".to_string(); b.len() - common];
    out.extend(a[common..].iter().cloned());
    Some(if out.is_empty() {
        ".".into()
    } else {
        out.join("/")
    })
}
/// The scan root as a POSIX string: the one given, else the active one.
fn root_string(scan_root: Option<&std::path::Path>) -> Option<String> {
    scan_root
        .map(std::path::Path::to_path_buf)
        .or_else(crate::extractors::markdown::active_scan_root)
        .map(|root| posix(&crate::fsutil::path_string(&root)))
}
/// The corpus files a joined path names when the citing document is absolute
/// and the corpus relative: a unique corpus path the joined path ends with,
/// inside the document's own directory tree.
fn mixed_form_suffix(
    joined: &str,
    doc_file: &str,
    source_files: &HashSet<String>,
) -> Option<String> {
    let doc = posix(doc_file);
    let mut matches = source_files.iter().filter(|sf| {
        joined == sf.as_str()
            || (joined.ends_with(&format!("/{sf}")) && {
                let prefix = &joined[..joined.len() - sf.len()];
                prefix.ends_with('/') && doc.starts_with(prefix)
            })
    });
    let first = matches.next()?;
    matches.next().is_none().then(|| first.clone())
}
/// `_match_cited_file_any_form`: [`match_cited_file`], and when a partial
/// rebuild mixes path forms (an absolute citing document against a relative
/// corpus) a suffix match anchored to the scan root (Graphify 0.9.105, #4804).
pub fn match_cited_file_any_form(
    cited: &str,
    doc_file: &str,
    source_files: &HashSet<String>,
    form_mismatch: bool,
    scan_root: Option<&std::path::Path>,
) -> Option<String> {
    let matched = match_cited_file(cited, doc_file, source_files);
    if matched.is_some() || !form_mismatch {
        return matched;
    }
    let joined = join_norm(dirname(&posix(doc_file)), &posix(cited));
    if let Some(root) = root_string(scan_root) {
        let rel = posix(&relpath(&joined, &root)?);
        if rel.starts_with("..") || is_abs(&rel) {
            return None;
        }
        let mut matches = source_files
            .iter()
            .filter(|sf| rel == **sf || rel.ends_with(&format!("/{sf}")));
        let first = matches.next()?;
        return matches.next().is_none().then(|| first.clone());
    }
    mixed_form_suffix(&joined, doc_file, source_files)
}
/// `_match_file_link`: an authored link to a source file resolves strictly
/// against its target.
pub fn match_file_link(
    cited: &str,
    doc_file: &str,
    source_files: &HashSet<String>,
    form_mismatch: bool,
    scan_root: Option<&std::path::Path>,
) -> Option<String> {
    let relative = join_norm(dirname(&posix(doc_file)), &posix(cited));
    if source_files.contains(&relative) {
        return Some(relative);
    }
    if !form_mismatch {
        return None;
    }
    if let Some(root) = root_string(scan_root) {
        let rel = posix(&relpath(&relative, &root)?);
        return (!rel.starts_with("..") && !is_abs(&rel) && source_files.contains(&rel))
            .then_some(rel);
    }
    mixed_form_suffix(&relative, doc_file, source_files)
}
pub fn evidence(
    node_id: &str,
    nodes_by_id: &HashMap<String, &Value>,
    parents: &Parents,
) -> HashSet<String> {
    let mut found = HashSet::new();
    let mut frontier = vec![node_id.to_owned()];
    let mut seen = HashSet::new();
    while let Some(id) = frontier.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        for owner in parents.get(&id).into_iter().flatten() {
            if let Some(node) = nodes_by_id.get(owner) {
                found.insert(symbol_label(node));
            }
            frontier.push(owner.clone());
        }
    }
    if let Some(node) = nodes_by_id.get(node_id) {
        for segment in posix(&text(node, "source_file"))
            .split('/')
            .filter(|s| !s.is_empty())
        {
            found.insert(segment.into());
            // os.path.splitext treats a run of leading dots as part of the stem.
            let stem = segment
                .rfind('.')
                .filter(|&at| segment[..at].chars().any(|c| c != '.'))
                .map_or(segment, |at| &segment[..at]);
            found.insert(stem.into());
        }
    }
    found
}
pub fn markdown_raw_calls(per_file: &[Value]) -> Vec<&Value> {
    markdown_raw_calls_any(per_file)
}
/// The Markdown mentions among the raw calls, in result order, from the
/// per-file results in either form. A call that is no object has no
/// `language` and is skipped.
pub fn markdown_raw_calls_any<P: PerFile>(per_file: &[P]) -> Vec<&P::R> {
    per_file
        .iter()
        .filter_map(PerFile::raw_calls)
        .flatten()
        .filter(|call| at(*call, "language").as_str() == Some("markdown"))
        .collect()
}
/// [`text`] of a raw-call record.
fn rtext<R: Rec>(record: &R, field: &str) -> String {
    record
        .rec_get(field)
        .map(python_compat::string)
        .unwrap_or_default()
}
fn resolve_chain(labels: &Labels, names: &[String], parents: &Parents) -> Option<String> {
    let mut candidates = labels.get(names.last()?).cloned().unwrap_or_default();
    for (index, owner_name) in names[..names.len() - 1].iter().rev().enumerate() {
        let owners: HashSet<_> = labels
            .get(owner_name)
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        candidates.retain(|candidate| {
            let mut chain = HashSet::from([candidate.clone()]);
            for _ in 0..=index {
                chain = chain
                    .iter()
                    .flat_map(|node| parents.get(node).into_iter().flatten().cloned())
                    .collect();
            }
            !chain.is_disjoint(&owners)
        });
    }
    if candidates.len() > 1 {
        // A class and its constructor (C# `Widget` and `.Widget()`) share a
        // folded label in one file: a candidate directly owned by another
        // candidate drops out, so `File.cs::Class` is the class while
        // `File.cs::Class::Class` still narrows to the constructor (Graphify
        // 0.9.130, #5883).
        let all: HashSet<String> = candidates.iter().cloned().collect();
        candidates.retain(|candidate| {
            parents
                .get(candidate)
                .is_none_or(|owners| owners.iter().all(|owner| !all.contains(owner)))
        });
    }
    (candidates.len() == 1).then(|| candidates.remove(0))
}
pub fn resolve_markdown_mentions(
    per_file: &[Value],
    all_nodes: &[Value],
    all_edges: &mut Vec<Value>,
) {
    resolve_markdown_mentions_any(per_file, all_nodes, all_edges);
}
/// `_add`: the `references` edge of a resolved mention, unless the graph has
/// it already; either way the citing section's citation of `target` is
/// recorded (Graphify 0.9.105, #4804: keyed by the heading or page, no
/// longer by the document).
fn add_mention<R: Rec, E: Rec>(
    call: &R,
    target: Option<String>,
    (confidence, score): (&str, f64),
    existing: &mut HashSet<(String, String)>,
    added: &mut Vec<E>,
    cited: &mut HashMap<String, HashSet<String>>,
) {
    let caller = rtext(call, "caller_nid");
    let Some(target) = target.filter(|target| *target != caller) else {
        return;
    };
    if existing.insert((caller.clone(), target.clone())) {
        added.push(reference(call, &caller, &target, confidence, score));
    }
    cited.entry(caller).or_default().insert(target);
}
fn reference<R: Rec, E: Rec>(
    call: &R,
    caller: &str,
    target: &str,
    confidence: &str,
    score: f64,
) -> E {
    edge_record(
        json!({"source":caller,"target":target,"relation":"references",
        "context":call.rec_get("context").unwrap_or(&json!("")),"confidence":confidence,"confidence_score":score,
        "source_file":call.rec_get("source_file").unwrap_or(&json!("")),"source_location":call.rec_get("source_location"),"weight":1.0}),
    )
}
/// [`resolve_markdown_mentions`] over the per-file results and the edges in
/// either form.
pub fn resolve_markdown_mentions_any<P: PerFile, E: Rec>(
    per_file: &[P],
    all_nodes: &[Value],
    all_edges: &mut Vec<E>,
) {
    let mentions = markdown_raw_calls_any(per_file);
    if mentions.is_empty() {
        return;
    }
    let mut by_label = Labels::new();
    let mut by_file = HashMap::<String, Labels>::new();
    for node in all_nodes.iter().filter(|node| {
        truthy(&node["id"]) && node["file_type"].as_str() == Some("code") && !is_file_node(node)
    }) {
        let label = symbol_label(node);
        if label.is_empty() {
            continue;
        }
        let id = text(node, "id");
        if truthy(&node["_callable"]) {
            by_label.entry(label.clone()).or_default().push(id.clone());
        }
        let file = posix(&text(node, "source_file"));
        if !file.is_empty() {
            by_file
                .entry(file)
                .or_default()
                .entry(label)
                .or_default()
                .push(id);
        }
    }
    let source_files = by_file.keys().cloned().collect();
    let mut parents = Parents::new();
    for edge in all_edges.iter() {
        if CONTAINMENT_RELATIONS.contains(&at(edge, "relation").as_str().unwrap_or("")) {
            parents
                .entry(python_compat::string(at(edge, "target")))
                .or_default()
                .insert(python_compat::string(at(edge, "source")));
        }
    }
    let nodes_by_id: HashMap<String, &Value> = all_nodes
        .iter()
        .filter(|node| truthy(&node["id"]))
        .map(|node| (text(node, "id"), node))
        .collect();
    let mut existing: HashSet<(String, String)> = all_edges
        .iter()
        .filter(|edge| at(*edge, "relation").as_str() == Some("references"))
        .map(|edge| {
            (
                python_compat::string(at(edge, "source")),
                python_compat::string(at(edge, "target")),
            )
        })
        .collect();
    // `_method_owner`: the class that owns a node when it is a method, not a
    // function. Parents are a set upstream; the smallest id decides a tie.
    let method_owner = |id: &str| -> Option<String> {
        parents
            .get(id)
            .into_iter()
            .flatten()
            .filter(|parent| {
                nodes_by_id
                    .get(*parent)
                    .is_some_and(|n| truthy(&n["_callable_class"]))
            })
            .min()
            .cloned()
    };
    // `_target`: the node a mention resolves to, and the confidence of the match.
    let resolve = |call: &P::R, names: &[String]| -> (Option<String>, &'static str, f64) {
        if truthy(at(call, "path")) {
            let Some(file) = match_cited_file(
                &rtext(call, "path"),
                &posix(&rtext(call, "source_file")),
                &source_files,
            ) else {
                return (None, "EXTRACTED", 1.0);
            };
            return (
                resolve_chain(&by_file[&file], names, &parents),
                "EXTRACTED",
                1.0,
            );
        }
        let callee = &names[names.len() - 1];
        // Only a bare builtin-named mention is skipped: a dotted one such as
        // `Repository.open` carries qualifier evidence (Graphify 0.9.103).
        if names.len() == 1 && LANGUAGE_BUILTIN_GLOBALS.contains(&callee.as_str()) {
            return (None, "INFERRED", 0.95);
        }
        let by_name = by_label.get(callee).into_iter().flatten();
        let mut candidates: Vec<&String> = by_name
            .clone()
            .filter(|id| {
                let found = evidence(id, &nodes_by_id, &parents);
                names[..names.len() - 1]
                    .iter()
                    .all(|qualifier| found.contains(qualifier))
            })
            .collect();
        if candidates.is_empty() && truthy(at(call, "ns_qualified")) {
            // A PSR-4 namespace root (`App\`) has no path segment: when no
            // candidate accounts for the whole chain, the leading qualifiers a
            // candidate cannot account for are dropped; a qualifier that does
            // match keeps discriminating (Graphify 0.9.103, #4610).
            candidates = by_name
                .filter(|id| {
                    let found = evidence(id, &nodes_by_id, &parents);
                    let wanted = &names[..names.len() - 1];
                    let first = wanted
                        .iter()
                        .position(|q| found.contains(q))
                        .unwrap_or(wanted.len());
                    wanted[first..].iter().all(|q| found.contains(q))
                })
                .collect();
        }
        (
            (candidates.len() == 1).then(|| candidates[0].clone()),
            "INFERRED",
            0.95,
        )
    };
    // `_section_chain`: a heading or page plus every heading enclosing it. A
    // citation under a heading licenses bare mentions in that section and the
    // sections nested in it, never a sibling (Graphify 0.9.105, #4804).
    let section_chain = |caller: &str| -> HashSet<String> {
        let mut chain = HashSet::from([caller.to_owned()]);
        let mut frontier = vec![caller.to_owned()];
        while let Some(id) = frontier.pop() {
            for parent in parents.get(&id).into_iter().flatten() {
                if chain.insert(parent.clone()) {
                    frontier.push(parent.clone());
                }
            }
        }
        chain
    };
    // Targets each heading or page already cites: section-scoped evidence
    // for passes 2b and 2c.
    let mut cited: HashMap<String, HashSet<String>> = HashMap::new();
    // New edges are appended after the pass; the loop reads none of them.
    let mut added: Vec<E> = vec![];
    // Files cited by file spans, path-qualified mentions or links (#4804).
    let code_file_nodes: HashMap<String, String> = all_nodes
        .iter()
        .filter(|node| {
            truthy(&node["id"])
                && node["file_type"].as_str() == Some("code")
                && truthy(&node["source_file"])
                && is_file_node(node)
        })
        .map(|node| (posix(&text(node, "source_file")), text(node, "id")))
        .collect();
    // An embedded image is cited the same deferred way, but its nodes come
    // from the semantic or vision pass (content-derived ids, often several
    // per image): every image-type node of the cited file is a target
    // (Graphify 0.9.130, #5887).
    let mut image_file_nodes: HashMap<String, Vec<String>> = HashMap::new();
    for node in all_nodes.iter() {
        if truthy(&node["id"])
            && node["file_type"].as_str() == Some("image")
            && truthy(&node["source_file"])
        {
            image_file_nodes
                .entry(posix(&text(node, "source_file")))
                .or_default()
                .push(text(node, "id"));
        }
    }
    let citable: HashSet<String> = code_file_nodes
        .keys()
        .chain(image_file_nodes.keys())
        .cloned()
        .collect();
    // A partial rebuild may mix an absolute document with a relative corpus.
    let corpus_relative = citable.iter().any(|file| !is_abs(file));
    let root = crate::extractors::markdown::active_scan_root();
    let match_file = |call: &P::R, strict: bool| -> Option<String> {
        let document = posix(&rtext(call, "source_file"));
        let mismatch = is_abs(&document) && corpus_relative;
        let cited = rtext(call, "path");
        if strict {
            match_file_link(&cited, &document, &citable, mismatch, root.as_deref())
        } else {
            match_cited_file_any_form(&cited, &document, &citable, mismatch, root.as_deref())
        }
    };
    let mut cited_files: HashMap<String, HashSet<String>> = HashMap::new();
    for call in &mentions {
        if !truthy(at(*call, "path")) {
            continue;
        }
        let caller = match call.rec_get("evidence_owner").filter(|owner| truthy(owner)) {
            Some(owner) => python_compat::string(owner),
            None => rtext(*call, "caller_nid"),
        };
        if caller.is_empty() {
            continue;
        }
        let strict = truthy(at(*call, "file_link")) && !truthy(at(*call, "wikilink"));
        if let Some(file) = match_file(call, strict) {
            cited_files.entry(caller).or_default().insert(file);
        }
    }
    // A link to a scanned source file is a page --references--> file edge.
    for call in &mentions {
        if !truthy(at(*call, "file_link")) {
            continue;
        }
        let caller = rtext(*call, "caller_nid");
        if caller.is_empty() || !nodes_by_id.contains_key(&caller) || !truthy(at(*call, "path")) {
            continue;
        }
        let mut targets = vec![];
        if let Some(file) = match_file(call, !truthy(at(*call, "wikilink"))) {
            targets.extend(code_file_nodes.get(&file).cloned());
            targets.extend(image_file_nodes.get(&file).into_iter().flatten().cloned());
        }
        for target in targets {
            if target == caller || !existing.insert((caller.clone(), target.clone())) {
                continue;
            }
            added.push(reference(*call, &caller, &target, "EXTRACTED", 1.0));
        }
    }
    // Pass 1: explicit evidence resolves on its own (a cited path, a dotted
    // qualifier chain, or a trailing `()`). Pass 2 takes the bare,
    // parenthesis-less, single-name mentions, where the word alone (`redis`,
    // `data`) is as often prose as a reference.
    let mut bare = vec![];
    for call in mentions {
        let caller = rtext(call, "caller_nid");
        let callee = rtext(call, "callee")
            .trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
            .to_owned();
        if caller.is_empty() || callee.is_empty() || !nodes_by_id.contains_key(&caller) {
            continue;
        }
        let mut names: Vec<String> = at(call, "qualifiers")
            .as_array()
            .into_iter()
            .flatten()
            .map(python_compat::string)
            .collect();
        names.push(callee);
        let span = call
            .rec_get("context")
            .filter(|context| truthy(context))
            .map(python_compat::string)
            .unwrap_or_default();
        if truthy(at(call, "path")) || names.len() > 1 || span.contains('(') {
            let (target, confidence, score) = resolve(call, &names);
            add_mention(
                call,
                target,
                (confidence, score),
                &mut existing,
                &mut added,
                &mut cited,
            );
        } else {
            bare.push((call, names));
        }
    }
    // Pass 2a: a class, or a free function with a distinct name (snake_case,
    // camelCase, PascalCase in a PascalCase-export language), is specific
    // enough; methods and prose-like functions wait for evidence.
    let mut methods = vec![];
    let mut functions = vec![];
    for (call, names) in bare {
        let (target, confidence, score) = resolve(call, &names);
        let Some(target) = target else {
            continue;
        };
        let node = nodes_by_id.get(&target).copied();
        if node.is_some_and(|n| truthy(&n["_callable_class"])) {
            add_mention(
                call,
                Some(target),
                (confidence, score),
                &mut existing,
                &mut added,
                &mut cited,
            );
        } else if let Some(owner) = method_owner(&target) {
            methods.push((call, target, owner, confidence, score));
        } else {
            let (label, file) = node.map_or_else(Default::default, |n| {
                (symbol_label(n), text(n, "source_file"))
            });
            let prose_like = if label.chars().next().is_some_and(char::is_uppercase) {
                !is_pascal_case_export_language(&file)
            } else {
                is_prose_like_label(&label)
            };
            if prose_like {
                functions.push((call, target, confidence, score));
            } else {
                add_mention(
                    call,
                    Some(target),
                    (confidence, score),
                    &mut existing,
                    &mut added,
                    &mut cited,
                );
            }
        }
    }
    // Pass 2b: a bare method name is evidence only when its section, or a
    // section enclosing it, already cites the class that owns it (#4609).
    for (call, target, owner, confidence, score) in methods {
        let chain = section_chain(&rtext(call, "caller_nid"));
        if chain
            .iter()
            .any(|c| cited.get(c).is_some_and(|targets| targets.contains(&owner)))
        {
            add_mention(
                call,
                Some(target),
                (confidence, score),
                &mut existing,
                &mut added,
                &mut cited,
            );
        }
    }
    // Pass 2c: a bare prose-like free function name needs its defining file,
    // or a symbol from it, cited in the section chain (#4804).
    for (call, target, confidence, score) in functions {
        let target_file = nodes_by_id
            .get(&target)
            .map(|n| posix(n["source_file"].as_str().unwrap_or("")))
            .unwrap_or_default();
        if target_file.is_empty() {
            continue;
        }
        let chain = section_chain(&rtext(call, "caller_nid"));
        let file_cited = chain.iter().any(|c| {
            cited_files
                .get(c)
                .is_some_and(|files| files.contains(&target_file))
        });
        let symbol_cited = || {
            chain
                .iter()
                .flat_map(|c| cited.get(c).into_iter().flatten())
                .any(|t| {
                    nodes_by_id.get(t).is_some_and(|n| {
                        posix(n["source_file"].as_str().unwrap_or("")) == target_file
                    })
                })
        };
        if file_cited || symbol_cited() {
            add_mention(
                call,
                Some(target),
                (confidence, score),
                &mut existing,
                &mut added,
                &mut cited,
            );
        }
    }
    append_edges(all_edges, added);
}
