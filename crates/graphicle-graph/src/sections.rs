// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/sections.py
//! The text of a Markdown section, read from its source file (Graphify
//! 0.9.110, 0391b037; #5385; 1eafd65a).
//!
//! A heading node records the line its heading sits on. The section it opens
//! is found at read time from the current file: it runs to the line before
//! the next heading of the same or a shallower level, so it includes its
//! subsections. The boundary is never stored, so an edit inside a section
//! cannot make it stale, and graphs built before this module work unchanged.
//! Heading detection is the Markdown extractor's own
//! ([`crate::extractors::markdown::headings`]).
//!
//! Reads are confined to the project root: a path on another machine is
//! refused before any filesystem call, and a path (or a link) that leaves
//! the root is refused after resolution. Control characters other than tab
//! are stripped and secrets redacted.
use crate::graph::Graph;
use crate::serve_search::{self as search, SearchIndex};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// `DEFAULT_MAX_CHARS`.
pub const DEFAULT_MAX_CHARS: usize = 8000;
/// `_MARKDOWN_SUFFIXES`: the suffixes extraction reads as Markdown.
pub const MARKDOWN_SUFFIXES: &[&str] = crate::markdown_resolution::MARKDOWN_MENTION_SUFFIXES;

/// A section read from its file: 1-based inclusive lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub source_file: String,
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub truncated: bool,
    pub moved: bool,
}

fn text_of(node: &Value, key: &str) -> String {
    match &node[key] {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn sanitize(text: &str) -> String {
    crate::security::sanitize_label(&Value::String(text.to_string()))
}

/// The lowercased suffix of a path's file name, `.md` for `docs/a.MD`.
fn suffix_of(source_file: &str) -> String {
    let name = source_file.rsplit(['/', '\\']).next().unwrap_or("");
    match name.rfind('.') {
        Some(i) if i > 0 => name[i..].to_lowercase(),
        _ => String::new(),
    }
}

/// `is_section_node`: a Markdown heading or page.
pub fn is_section_node(node: &Value) -> bool {
    matches!(node["node_kind"].as_str(), Some("heading" | "page"))
        && MARKDOWN_SUFFIXES.contains(&suffix_of(&text_of(node, "source_file")).as_str())
}

/// The node of graph node `i` as the section reader takes it.
pub fn node_value(g: &Graph, i: usize) -> Value {
    let mut node = json!({"id": search::id(g, i)});
    for key in [
        "label",
        "node_kind",
        "source_file",
        "source_location",
        "repo",
    ] {
        let value = search::field(g, i, key);
        if !value.is_null() {
            node[key] = value.clone();
        }
    }
    node
}

/// `_resolve_inside`: the file `source_file` names, or `None` when it is on
/// another machine, resolves outside `root`, or is one the scan leaves out
/// as holding secrets (`.env`, a key), whatever name a graph gives it.
pub(crate) fn resolve_inside(source_file: &str, root: &Path) -> Option<PathBuf> {
    let named = Path::new(source_file);
    if crate::fsutil::is_unc_like(named) || crate::fsutil::is_unc_like(root) {
        return None;
    }
    let candidate = if named.is_absolute() {
        named.to_path_buf()
    } else {
        root.join(named)
    };
    if !crate::fsutil::may_follow(&candidate) {
        return None;
    }
    let resolved = candidate.canonicalize().ok()?;
    let root = root.canonicalize().ok()?;
    let below = resolved.strip_prefix(&root).ok()?;
    (!crate::fsutil::is_unc_like(&resolved) && !crate::detect_types::is_sensitive(below))
        .then_some(resolved)
}

/// The most bytes a section read (and a lookup command's) reads from one
/// file: [`crate::security::MAX_TEXT_BYTES`] (10 MiB).
pub const MAX_READ_BYTES: u64 = crate::security::MAX_TEXT_BYTES as u64;

/// The text of `path`, decoded as [`crate::extractors::base::read_source_text`]
/// decodes it, read with the lookup commands' guards. The file is opened as
/// [`crate::fsutil::open_local`] opens it (a link to another machine refused,
/// no link followed at the last part, a named pipe not waited on) and must
/// be a regular file; at most [`MAX_READ_BYTES`] + 1 bytes are read, so a
/// file past the limit, one that grew past it after it was checked, or a
/// device is refused rather than read to its end.
pub(crate) fn read_bounded(path: &Path) -> std::io::Result<String> {
    use std::io::{Error, ErrorKind, Read};
    let file = crate::fsutil::open_local(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::new(ErrorKind::InvalidInput, "not a regular file"));
    }
    let mut raw = Vec::new();
    file.take(MAX_READ_BYTES + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_READ_BYTES {
        return Err(Error::new(
            ErrorKind::InvalidData,
            format!("larger than {MAX_READ_BYTES} bytes"),
        ));
    }
    Ok(source_text(&raw))
}

/// A source file's bytes as text, its line ends as `\n`.
pub(crate) fn source_text(raw: &[u8]) -> String {
    let decoded = crate::extractors::base::decode_source(raw).0;
    let text = String::from_utf8_lossy(&decoded);
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text.into_owned()
    }
}

/// Whether a root marker beside a graph that lies in no output folder of the
/// configured name (`--graph examples/graph.json`, or `--graph graph.json`
/// in the output folder itself) may name `root`: the graph's own `folder`, a
/// folder below it or one beside it, below the folder that holds it, as an
/// output folder of another name has (`graphicle-out/` beside `src/`). A
/// folder that is the top of a checkout has the project in it, not beside
/// it. An output folder the user configured by its full path is theirs, and
/// so is its marker.
fn marker_stays_near(root: &Path, folder: &Path) -> bool {
    let real = |path: &Path| crate::extractors::resolution::resolved(path);
    let folder = real(&crate::detect_ignore::absolute_lexical(folder));
    let output = Path::new(crate::paths::OUT_DIR.as_str());
    if output.is_absolute() && real(output) == folder {
        return true;
    }
    let checkout = [".git", ".hg", ".svn", ".jj"]
        .iter()
        .any(|name| std::fs::symlink_metadata(folder.join(name)).is_ok());
    let around = match folder.parent() {
        Some(parent) if !checkout && parent.parent().is_some() => parent,
        _ => &folder,
    };
    real(root).starts_with(around)
}

/// `section_root`: the folder section reads are confined to, for the graph
/// at `gp`. For a graph in `<project>/.graphicle` a root marker may only
/// narrow the root to a folder inside the project, never widen it, so a
/// committed marker cannot open the rest of the disk to reads. For a graph
/// elsewhere it may name a folder near the graph ([`marker_stays_near`]);
/// upstream takes any.
pub fn section_root(gp: &Path) -> PathBuf {
    let output = Path::new(crate::paths::OUT_DIR.as_str());
    let parts: Vec<_> = output
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect();
    let parent = gp
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mine: Vec<_> = parent
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect();
    if !parts.is_empty()
        && !output.is_absolute()
        && !parts
            .iter()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        && mine.len() >= parts.len()
        && mine[mine.len() - parts.len()..] == parts[..]
    {
        let mut project = parent;
        for _ in 0..parts.len() {
            project = project.parent().unwrap_or(Path::new(""));
        }
        let ceiling = if project.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            project.to_path_buf()
        };
        let root = crate::cli_commands::read_confined_root_marker(
            &parent.join(".graphicle_root"),
            &ceiling,
        )
        .unwrap_or_else(|| crate::cli_commands::graph_root_for(gp));
        let inside = match (root.canonicalize(), ceiling.canonicalize()) {
            (Ok(r), Ok(p)) => {
                !crate::fsutil::is_unc_like(&r) && crate::fsutil::path_starts_with(&r, &p)
            }
            _ => false,
        };
        if inside { root } else { ceiling }
    } else {
        let marker = parent.join(".graphicle_root");
        let root = if crate::fsutil::may_follow(&marker)
            && let Ok(file) = crate::fsutil::open_no_follow(&marker)
            && file.metadata().is_ok_and(|m| m.is_file())
        {
            use std::io::Read;
            let mut bytes = Vec::new();
            let _ = file.take(4097).read_to_end(&mut bytes);
            if bytes.len() <= 4096 {
                std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
                    .ok()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !crate::fsutil::is_unc_like(Path::new(s)))
                    .map(|s| {
                        let p = Path::new(s);
                        if p.is_absolute() {
                            p.to_path_buf()
                        } else {
                            parent.join(p)
                        }
                    })
                    .filter(|p| crate::fsutil::may_follow(p) && p.is_dir())
                    .map(|p| crate::fsutil::resolve_missing(&p).unwrap_or(p))
            } else {
                None
            }
        } else {
            None
        }
        .unwrap_or_else(|| parent.to_path_buf());
        if marker_stays_near(&root, parent) {
            root
        } else {
            parent.to_path_buf()
        }
    }
}

fn update_hint() -> String {
    format!(
        "Run `{} update .` to refresh the graph.",
        crate::cli::program()
    )
}

/// `read_section`: the section a heading (or page) node opens, or the
/// reason it cannot be read.
pub fn read_section(
    node: &Value,
    root: &Path,
    max_chars: usize,
) -> std::result::Result<Section, String> {
    let label = text_of(node, "label");
    let source_file = text_of(node, "source_file");
    if !is_section_node(node) {
        return Err(format!(
            "'{label}' is not a Markdown heading or page. get_section reads Markdown sections only."
        ));
    }
    if crate::build::truthy(&node["repo"]) {
        return Err(format!(
            "'{label}' comes from a merged multi-repo graph. Read it from that repo's own graph."
        ));
    }
    let Some(path) = resolve_inside(&source_file, root) else {
        return Err(format!(
            "Refusing to read '{source_file}': it is outside the project."
        ));
    };
    let text = read_bounded(&path).map_err(|e| format!("Could not read {source_file}: {e}"))?;
    let lines: Vec<&str> = crate::fsutil::split_lines(&text).collect();
    let mut moved = false;
    let (start, mut end) = if node["node_kind"] == "page" {
        let (_, body_start) = crate::extractors::markdown::split_frontmatter(&lines);
        (body_start + 1, lines.len())
    } else {
        let location = text_of(node, "source_location");
        let recorded = location
            .trim()
            .strip_prefix('L')
            .filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|d| d.parse::<usize>().ok())
            .unwrap_or(0);
        let heads = crate::extractors::markdown::headings(&lines);
        let same = heads
            .iter()
            .filter(|h| h.2 == label || sanitize(&h.2) == sanitize(&label))
            .collect::<Vec<_>>();
        // The recorded line wins. A heading that moved is followed only when
        // its title is unique in the file; with several, a guess could
        // return the wrong one.
        let hit = same
            .iter()
            .find(|h| h.0 == recorded)
            .or(if same.len() == 1 { same.first() } else { None });
        let Some(&&(line, level, _)) = hit else {
            return Err(format!(
                "'{label}' is no longer at line {recorded} of {source_file}. {}",
                update_hint()
            ));
        };
        moved = line != recorded;
        let end = heads
            .iter()
            .find(|(ln, lv, _)| *ln > line && *lv <= level)
            .map_or(lines.len(), |(ln, _, _)| ln - 1);
        (line, end)
    };
    while end > start && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    if end < start || start == 0 || start > lines.len() {
        return Err(format!("{source_file} has no text for '{label}'."));
    }
    let body = lines[start - 1..end]
        .iter()
        .map(|line| {
            line.chars()
                .filter(|c| *c == '\t' || !(('\x00'..='\x1f').contains(c) || *c == '\x7f'))
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut body = crate::security::redact_secrets(&body);
    let truncated = body.chars().count() > max_chars;
    if truncated {
        body = body.chars().take(max_chars).collect();
    }
    Ok(Section {
        source_file: sanitize(&source_file),
        start,
        end,
        text: body,
        truncated,
        moved,
    })
}

/// `format_section`.
pub fn format_section(section: &Section, label: &str) -> String {
    let mut out = vec![format!(
        "Section: {label}  [{}:L{}-L{}]",
        section.source_file, section.start, section.end
    )];
    if section.moved {
        out.push(format!(
            "Note: The heading moved since indexing; run `{} update .` to refresh the graph.",
            crate::cli::program()
        ));
    }
    if section.truncated {
        out.push(format!(
            "Note: Truncated; read {} lines {}-{} for the rest.",
            section.source_file, section.start, section.end
        ));
    }
    out.push(String::new());
    out.push(section.text.clone());
    out.join("\n")
}

/// `resolve_section_query`: a heading label, node id or `path::Heading` to
/// one node. A node id wins outright. Otherwise a name that lands on a
/// non-section node is retried against the section nodes alone, so a code
/// symbol cannot hide a heading; an ambiguity among sections is reported
/// as such (1eafd65a). The retry runs on its own graph and index, so it
/// shares no search state with the full graph (#5385).
pub fn resolve_section_query(
    g: &Graph,
    index: &SearchIndex,
    query: &str,
) -> std::result::Result<usize, String> {
    let first = crate::serve_find::resolve(g, index, query);
    if let Ok(i) = first
        && (search::id(g, i) == query || is_section_node(&node_value(g, i)))
    {
        return Ok(i);
    }
    let keep = (0..g.nodes.len())
        .filter(|&i| is_section_node(&node_value(g, i)))
        .collect::<Vec<_>>();
    if !keep.is_empty()
        && let Ok(sections) = g.induced_subgraph(&keep)
    {
        let sections_index = SearchIndex::new(&sections);
        match crate::serve_find::resolve(&sections, &sections_index, query) {
            // The induced graph keeps the nodes in their original order.
            Ok(j) => return Ok(keep[j]),
            Err(e) if crate::serve_find::is_ambiguity_refusal(Some(&e)) => return Err(e),
            Err(_) => {}
        }
    }
    first
}
