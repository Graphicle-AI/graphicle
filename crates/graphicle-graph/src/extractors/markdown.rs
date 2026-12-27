// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/markdown.py
//! Port of graphify/extractors/markdown.py at the pinned Graphify commit.
use super::{base::file_stem, markdown_data};
use crate::{fsutil, ids::make_id, io_compat, path_syntax, regex_compat, security};
use fancy_regex::Regex as FancyRegex;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};
use unicode_normalization::UnicodeNormalization;

const LINKABLE: &[&str] = &[".md", ".mdx", ".qmd", ".markdown", ".rst", ".txt"];
pub const FRONTMATTER_MAX_LINES: usize = 200;
// A destination is `<bracketed>`, the only CommonMark form that may hold
// spaces (`[t](<My Note.md>)`), tried first and followed only by a title, or a
// bare run without whitespace; callers take whichever group matched (#4178).
static INLINE: LazyLock<FancyRegex> = LazyLock::new(|| {
    fancy(concat!(
        r"(?<!\!)\[[^\]]*\]\(\s*(?:",
        r#"<([^<>\n]+)>\s*(?:"[^"\n]*"|'[^'\n]*'|\([^()\n]*\))?\s*"#,
        r"|<?([^)\s>]+)>?(?:\s+[^)]*)?",
        r")\)",
    ))
});
// Group 1 is the page (empty for a same-page `[[#Heading]]`), group 2 the heading
// fragment; a table-escaped alias pipe `\|` is not part of the page (PRs #3450, #3772).
/// `_MD_PREDICATE_RE` (Graphify 0.9.132, #6072): the whole text before a
/// wikilink is `name::`, optionally after a list marker.
static PREDICATE: LazyLock<Regex> =
    LazyLock::new(|| regex_compat::compile(r"^\s*(?:[-*+]\s+)?(\w[\w.-]*)::\s*$"));
static WIKI: LazyLock<FancyRegex> =
    LazyLock::new(|| fancy(r"(?<!\!)\[\[([^\]|#]*?)(?:#([^\]|]*))?(?:\\?\|[^\]]*)?\]\]"));
static CODE: LazyLock<FancyRegex> = LazyLock::new(|| fancy(r"(?<!`)(`+)(?!`)(.+?)(?<!`)\1(?!`)"));
// Group 1 is the label, groups 2 and 3 the destination (Graphify 0.9.105,
// #4806).
static REF: LazyLock<FancyRegex> = LazyLock::new(|| {
    fancy(r#"^\s{0,3}\[([^\]]+)\]:\s*(?:<([^<>\n]+)>(?=\s*(?:["'(]|$))|<?([^\s>]+)>?)"#)
});
/// `_MD_REF_LINK_RE`: a reference-style link use, `[text][label]` or
/// `[label][]`. The label resolves to a separate definition, so the use, not
/// the definition, carries the citation evidence for its section (#4804).
static REF_LINK: LazyLock<FancyRegex> = LazyLock::new(|| fancy(r"(?<!\!)\[([^\]]*)\]\[([^\]]*)\]"));
/// `_MD_IMAGE_RE` (Graphify 0.9.130, #5887): an inline image embed
/// `![alt](target)`, the inline-link destination grammar with the leading
/// `!` required.
static IMAGE: LazyLock<FancyRegex> = LazyLock::new(|| {
    fancy(concat!(
        r"!\[[^\]]*\]\(\s*(?:",
        r#"<([^<>\n]+)>\s*(?:"[^"\n]*"|'[^'\n]*'|\([^()\n]*\))?\s*"#,
        r"|<?([^)\s>]+)>?(?:\s+[^)]*)?",
        r")\)",
    ))
});
/// `_MD_FILE_SPAN_RE`: a code span naming a file path (`graphify/build.py`).
static FILE_SPAN: LazyLock<Regex> =
    LazyLock::new(|| regex_compat::compile(r"^([A-Za-z0-9_./\-]+\.([A-Za-z0-9]+))$"));
// An ATX heading per CommonMark (Graphify 0.9.97, #4790): up to three
// spaces of indent, 1-6 `#`, whitespace and the text; a closing run of `#`
// after whitespace is not part of the text (`## Setup ##` is "Setup", while
// `## C#` keeps its `#`).
static HEADING: LazyLock<Regex> =
    LazyLock::new(|| regex_compat::compile(r"^ {0,3}(#{1,6})[ \t]+(.+)$"));
static HEADING_CLOSE: LazyLock<Regex> =
    LazyLock::new(|| regex_compat::compile(r"(?:^|[ \t]+)#+[ \t]*$"));
// A fenced code block line (Graphify 0.9.97, #4787): a run of 3+ backticks
// or tildes, then the rest of the line.
static FENCE: LazyLock<Regex> = LazyLock::new(|| regex_compat::compile(r"^\s*(`{3,}|~{3,})(.*)$"));
/// `_fence_open`: `(fence char, run length)` when `line` opens a fenced
/// block. A backtick fence's info string holds no backtick, so a line that
/// starts with an inline code span is prose.
fn fence_open(line: &str) -> Option<(char, usize)> {
    let c = FENCE.captures(line)?;
    let (run, rest) = (&c[1], &c[2]);
    let mark = run.chars().next()?;
    if mark == '`' && rest.contains('`') {
        return None;
    }
    Some((mark, run.len()))
}
/// `_MD_HTML_COMMENT_OPEN_RE` (Graphify 0.9.132, #6167).
static HTML_COMMENT_OPEN: LazyLock<Regex> = LazyLock::new(|| regex_compat::compile(r"^ {0,3}<!--"));
/// `_html_comment_opens` (Graphify 0.9.132, #6167): `line` opens an HTML
/// comment block (CommonMark HTML block type 2: `<!--` up to three spaces
/// in) that stays open past it; the block runs to the first line holding
/// `-->`, and nothing inside it is Markdown. The close is searched from the
/// start of `<!--`, so `<!-->` and `<!--->` close at once.
fn html_comment_opens(line: &str) -> bool {
    HTML_COMMENT_OPEN
        .find(line)
        .is_some_and(|m| !line[m.start()..].contains("-->"))
}
/// `_fence_closes`: a run of the opener's character, at least as long, with
/// nothing but whitespace after it.
fn fence_closes(line: &str, fence: (char, usize)) -> bool {
    FENCE.captures(line).is_some_and(|c| {
        c[1].starts_with(fence.0) && c[1].len() >= fence.1 && strip(&c[2]).is_empty()
    })
}
/// `(line, level, title)` of every heading the extractor turns into a node:
/// ATX headings outside fenced blocks (fences are tracked from the first
/// line, frontmatter included) and below the frontmatter. The section reader
/// uses it (Graphify 0.9.110, `graphify/sections.py` `_headings`).
pub fn headings(lines: &[&str]) -> Vec<(usize, usize, String)> {
    let (_, body_start) = split_frontmatter(lines);
    let mut out = vec![];
    let mut fence: Option<(char, usize)> = None;
    let mut html_comment = false;
    for (i, text) in lines.iter().enumerate() {
        if html_comment {
            // Nothing inside `<!-- ... -->` is a heading or a fence
            // (Graphify 0.9.132, #6167).
            if text.contains("-->") {
                html_comment = false;
            }
            continue;
        }
        if let Some(open) = fence {
            if fence_closes(text, open) {
                fence = None;
            }
            continue;
        }
        if let Some(open) = fence_open(text) {
            fence = Some(open);
            continue;
        }
        if i < body_start {
            continue;
        }
        if html_comment_opens(text) {
            html_comment = true;
            continue;
        }
        if let Some(c) = HEADING.captures(text) {
            let title = HEADING_CLOSE.replace(strip(&c[2]), "").into_owned();
            if !title.is_empty() {
                out.push((i + 1, c[1].len(), title));
            }
        }
    }
    out
}
static PATH_MENTION: LazyLock<Regex> = LazyLock::new(|| {
    regex_compat::compile(
        r"^([A-Za-z0-9_./\-]+\.[A-Za-z0-9]+)::([A-Za-z_]\w*(?:::[A-Za-z_]\w*)*)(?:\(\))?$",
    )
});
static BARE_MENTION: LazyLock<Regex> =
    LazyLock::new(|| regex_compat::compile(r"^(?:[A-Za-z_]\w*\.)*([A-Za-z_]\w*)(?:\(\))?$"));
/// `_MD_NS_MENTION_RE` (Graphify 0.9.103, #4610): the namespace and member
/// chains other languages' docs write, `App\Services\Mailer` (PHP) and
/// `Mailer::send()` (PHP, Rust, C++): plain identifiers joined by `\` or `::`.
static NS_MENTION: LazyLock<Regex> =
    LazyLock::new(|| regex_compat::compile(r"^[A-Za-z_]\w*(?:(?:::|\\)[A-Za-z_]\w*)+(?:\(\))?$"));
/// `_MD_NS_NON_SYMBOL_RE`: `Foo::CONST` names a constant and `Foo::class` a
/// keyword; neither has a node to land on.
static NS_NON_SYMBOL: LazyLock<Regex> =
    LazyLock::new(|| regex_compat::compile(r"^(?:class|[A-Z][A-Z0-9_]*)$"));
static FLAT: LazyLock<Regex> =
    LazyLock::new(|| regex_compat::compile(r"^([A-Za-z0-9_][A-Za-z0-9_\-. ]*):\s*(.*)$"));

fn fancy(pattern: &str) -> FancyRegex {
    FancyRegex::new(&pattern.replace(r"\s", fsutil::PY_WHITESPACE))
        .expect("static Markdown pattern")
}
fn strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}

pub fn split_frontmatter<'a>(lines: &'a [&'a str]) -> (&'a [&'a str], usize) {
    if lines.first().is_none_or(|line| strip(line) != "---") {
        return (&[], 0);
    }
    for i in 1..lines.len().min(FRONTMATTER_MAX_LINES + 1) {
        if matches!(strip(lines[i]), "---" | "...") {
            return (&lines[1..i], i + 1);
        }
    }
    (&[], 0)
}
pub fn parse_frontmatter_fallback(lines: &[&str]) -> Map<String, Value> {
    let mut out = Map::new();
    for raw in lines {
        if raw
            .chars()
            .next()
            .is_none_or(|c| strip(&c.to_string()).is_empty())
        {
            continue;
        }
        if let Some(c) = FLAT.captures(strip(raw)) {
            let value = strip(&c[2]);
            if !value.is_empty() {
                out.insert(strip(&c[1]).into(), json!(value.trim_matches(['\'', '"'])));
            }
        }
    }
    out
}
pub fn parse_frontmatter(lines: &[&str]) -> Map<String, Value> {
    if lines.is_empty() {
        return Map::new();
    }
    match super::yaml_frontmatter::parse(&lines.join("\n")) {
        Ok(Value::Object(map)) => map,
        Ok(_) => Map::new(),
        Err(_) => parse_frontmatter_fallback(lines),
    }
}

// Scoped thread-local state replaces the Python extractor's active scan root.
// A guard restores the prior root, including during unwinding and nested scans.
thread_local! { static ACTIVE_ROOT: RefCell<Option<PathBuf>> = const { RefCell::new(None) }; }
/// The second field keeps the scan registered process wide
/// ([`crate::fsutil::begin_scan`]) while the guard lives.
pub struct ScanRootGuard(
    Option<PathBuf>,
    #[allow(dead_code)] Option<crate::fsutil::ScanScope>,
);
impl Drop for ScanRootGuard {
    fn drop(&mut self) {
        ACTIVE_ROOT.with(|root| *root.borrow_mut() = self.0.take());
    }
}
pub fn enter_scan_root(root: Option<&Path>) -> ScanRootGuard {
    ScanRootGuard(
        ACTIVE_ROOT.with(|old| old.replace(root.map(Path::to_path_buf))),
        root.map(crate::fsutil::begin_scan),
    )
}
pub fn active_scan_root() -> Option<PathBuf> {
    ACTIVE_ROOT.with(|root| root.borrow().clone())
}
/// Make `root` this thread's scan root, as the thread that handed it over
/// had it ([`crate::par::with_parse_stack`]): the scan it belongs to is
/// already registered by that thread.
pub(crate) fn carry_scan_root(root: Option<PathBuf>) -> ScanRootGuard {
    ScanRootGuard(ACTIVE_ROOT.with(|old| old.replace(root)), None)
}

pub type LinkIndex = HashMap<String, Vec<(usize, String, PathBuf)>>;
/// Built once per vault root and then only read: lookups share the index
/// rather than holding the lock through each one.
static LINK_CACHE: LazyLock<Mutex<HashMap<String, std::sync::Arc<LinkIndex>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
pub fn clear_link_index_cache() {
    LINK_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
}
pub fn nfc(text: &str) -> String {
    text.nfc().collect()
}
pub fn build_link_index(root: &Path) -> crate::Result<LinkIndex> {
    const MAX_WALK_DEPTH: usize = 256;
    let mut index = LinkIndex::new();
    let mut warnings = crate::detect_ignore::EncodingWarnings::default();
    let mut ignored = crate::detect_ignore::IgnoreState::new(root, &[], true, &mut warnings)?;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth >= MAX_WALK_DEPTH {
            continue;
        }
        crate::inputs::listing(&dir);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut dirs = Vec::new();
        for entry in entries.flatten() {
            // A link to another machine is not followed (GHSA-g6c9-j4vm-mwq4).
            if fsutil::entry_points_remote(&entry) {
                continue;
            }
            let path = entry.path();
            // IgnoreState anchors rules at the canonical scan root. Keep the
            // caller's path spelling in links, but compare the same relative
            // path beneath that canonical root (e.g. macOS /var -> /private/var).
            let ignore_path = ignored.root.join(path.strip_prefix(root).unwrap_or(&path));
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                if !name.starts_with('.')
                    && !markdown_data::SKIP_DIRS.contains(&name.as_str())
                    && !entry.file_type().is_ok_and(|kind| kind.is_symlink())
                    && !ignored.predicate(&ignore_path, &mut warnings)?
                {
                    dirs.push(path);
                }
            } else if LINKABLE.contains(&path_syntax::suffix(&name).to_lowercase().as_str())
                && !ignored.predicate(&ignore_path, &mut warnings)?
            {
                let rel = fsutil::path_string(path.strip_prefix(root).unwrap_or(&path))
                    .replace('\\', "/");
                index.entry(nfc(&name)).or_default().push((
                    rel.matches('/').count(),
                    nfc(&rel),
                    path,
                ));
            }
        }
        dirs.sort();
        for dir in dirs.into_iter().rev() {
            stack.push((dir, depth + 1));
        }
    }
    Ok(index)
}
pub fn vault_lookup(target: &str, root: &Path) -> crate::Result<Option<PathBuf>> {
    let index = {
        let cache = LINK_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let key = fsutil::path_string(root);
        if let Some(hit) = cache.get(&key) {
            std::sync::Arc::clone(hit)
        } else {
            drop(cache);
            let built = std::sync::Arc::new(build_link_index(root)?);
            let mut cache = LINK_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if cache.len() >= 64 && !cache.contains_key(&key) {
                cache.clear();
            }
            cache
                .entry(key)
                .or_insert_with(|| std::sync::Arc::clone(&built));
            built
        }
    };
    let target = nfc(&target.replace('\\', "/"));
    let Some(candidates) = index.get(target.rsplit('/').next().unwrap_or_default()) else {
        return Ok(None);
    };
    let nested = format!("/{target}");
    let mut matches = candidates
        .iter()
        .filter(|(_, rel, _)| rel == &target || rel.ends_with(&nested))
        .collect::<Vec<_>>();
    if matches.is_empty() {
        // Obsidian writes vault-relative paths, so scanning a folder below the
        // vault root meets links that start with that folder's own path
        // (`[[Corp/wiki/Fox]]` from inside `Corp/`, Graphify 0.9.93, #4559).
        // Drop the longest such leading run and match the rest from the root.
        let parts = target.split('/').collect::<Vec<_>>();
        let root_parts = root
            .components()
            .map(|part| nfc(&part.as_os_str().to_string_lossy()))
            .collect::<Vec<_>>();
        for k in (1..parts.len()).rev() {
            if k <= root_parts.len()
                && parts[..k]
                    .iter()
                    .zip(&root_parts[root_parts.len() - k..])
                    .all(|(part, root_part)| *part == root_part.as_str())
            {
                let rest = parts[k..].join("/");
                matches = candidates
                    .iter()
                    .filter(|(_, rel, _)| *rel == rest)
                    .collect();
                break;
            }
        }
    }
    Ok(matches.into_iter().min().map(|(_, _, path)| path.clone()))
}

/// `os.path.relpath(path, start)`: both made absolute against the working
/// directory and normalized, then up from `start` to the common prefix and
/// down. Another Windows drive has no relative form: the path itself.
fn relpath(path: &Path, start: &Path) -> String {
    let absolute = |p: &Path| {
        if p.is_absolute() {
            normpath(p)
        } else {
            normpath(&std::env::current_dir().unwrap_or_default().join(p))
        }
    };
    let (a, b) = (absolute(path), absolute(start));
    let (a, b): (Vec<_>, Vec<_>) = (a.components().collect(), b.components().collect());
    if a.first() != b.first() {
        return fsutil::path_string(path);
    }
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut parts = vec!["..".to_string(); b.len() - common];
    parts.extend(
        a[common..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}
fn normpath(path: &Path) -> PathBuf {
    let mut normalized = Vec::<String>::new();
    for part in path_syntax::posix_parts(&fsutil::path_string(path)) {
        if part == ".." {
            if normalized
                .last()
                .is_some_and(|p| p != ".." && p != "/" && p != "//")
            {
                normalized.pop();
            } else if normalized.first().is_none_or(|p| p != "/" && p != "//") {
                normalized.push(part);
            }
        } else {
            normalized.push(part);
        }
    }
    PathBuf::from(path_syntax::posix_join(&normalized))
}
/// `urllib.parse.unquote`: `%XX` escapes inside each ASCII run become bytes,
/// read as UTF-8 with U+FFFD for invalid sequences; other characters and
/// malformed escapes are kept as written.
fn unquote(text: &str) -> String {
    if !text.contains('%') {
        return text.to_owned();
    }
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let ascii = rest.find(|c: char| !c.is_ascii()).unwrap_or(rest.len());
        let (run, tail) = rest.split_at(ascii);
        let bytes = run.as_bytes();
        let mut decoded = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            match (
                bytes[i],
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            ) {
                (b'%', Some(high), Some(low)) => {
                    decoded.push(high << 4 | low);
                    i += 3;
                }
                (b, _, _) => {
                    decoded.push(b);
                    i += 1;
                }
            }
        }
        out.push_str(&String::from_utf8_lossy(&decoded));
        let other = tail.find(|c: char| c.is_ascii()).unwrap_or(tail.len());
        out.push_str(&tail[..other]);
        rest = &tail[other..];
    }
    out
}
/// `_percent_decoded`: an inline or reference destination is a URL, so a
/// space or a non-ASCII name is written percent-encoded (`My%20Note.md`); a
/// file literally named with the escape keeps precedence. Wikilinks carry the
/// note name verbatim and never come here (#4178).
fn percent_decoded(target: &str, source_dir: &Path) -> String {
    let decoded = unquote(target);
    if decoded == target {
        return decoded;
    }
    let parts = path_syntax::posix_parts(target);
    let literal = if path_syntax::suffix(path_syntax::posix_name(&parts)).is_empty() {
        format!("{target}.md")
    } else {
        target.to_owned()
    };
    if crate::inputs::is_file(&source_dir.join(literal)) {
        return target.to_owned();
    }
    decoded
}
fn is_external_link(target: &str) -> bool {
    let low = target.to_lowercase();
    target.contains("://")
        || ["mailto:", "tel:", "//", "data:"]
            .iter()
            .any(|prefix| low.starts_with(prefix))
}
pub fn resolve_markdown_link(
    raw: &str,
    source_dir: &Path,
    wikilink: bool,
) -> crate::Result<Option<PathBuf>> {
    resolve_link(raw, source_dir, wikilink, LinkExts::Documents)
}
/// The `exts` of `_resolve_markdown_link`: the extensions a link may name.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LinkExts {
    /// Documents only (the default).
    Documents,
    /// `_MD_CITEABLE_EXTS`: documents and source files.
    Citeable,
    /// `IMAGE_EXTENSIONS`, for an embedded image (Graphify 0.9.130, #5887).
    Images,
}
/// `_MD_CITEABLE_EXTS`: a link may also name a source file, which becomes a
/// file citation rather than a document edge (Graphify 0.9.105, #4804).
fn is_citeable(suffix: &str) -> bool {
    LINKABLE.contains(&suffix) || markdown_data::CODE_EXTENSIONS.contains(&suffix)
}
/// A source file, not a document or an asset.
fn is_code_suffix(suffix: &str) -> bool {
    markdown_data::CODE_EXTENSIONS.contains(&suffix) && !LINKABLE.contains(&suffix)
}
/// `_resolve_markdown_link` with `exts`.
fn resolve_link(
    raw: &str,
    source_dir: &Path,
    wikilink: bool,
    exts: LinkExts,
) -> crate::Result<Option<PathBuf>> {
    let raw = strip(raw)
        .split('#')
        .next()
        .unwrap_or_default()
        .split('?')
        .next()
        .unwrap_or_default();
    let mut target = strip(raw).to_owned();
    if target.is_empty() || is_external_link(&target) {
        return Ok(None);
    }
    if !wikilink {
        // Decoding can reveal a scheme or a protocol-relative `%2F%2Fhost`.
        target = percent_decoded(&target, source_dir);
        if is_external_link(&target) {
            return Ok(None);
        }
    }
    let parts = path_syntax::posix_parts(&target);
    let mut suffix = path_syntax::suffix(path_syntax::posix_name(&parts)).to_lowercase();
    if suffix.is_empty() {
        target.push_str(".md");
        suffix = ".md".into();
    }
    let linkable = match exts {
        LinkExts::Citeable => is_citeable(&suffix),
        LinkExts::Documents => LINKABLE.contains(&suffix.as_str()),
        LinkExts::Images => crate::analyze_data::IMAGE_EXTENSIONS.contains(&suffix.as_str()),
    };
    if !linkable {
        if !wikilink {
            return Ok(None);
        }
        // The suffix may be part of the note name (`[[v1.2 release]]`): keep
        // the link only when `<name>.md` exists. A literal target the engine
        // indexes itself (`[[pic.png]]` beside `pic.png.md`) keeps precedence
        // (#3904).
        let literal = normpath(&source_dir.join(&target));
        if crate::inputs::is_file(&literal) && crate::detect::classify_file(&literal).is_some() {
            return Ok(None);
        }
        return Ok(
            resolve_markdown_link(&format!("{target}.md"), source_dir, true)
                .ok()
                .flatten()
                .filter(|hit| crate::inputs::is_file(hit)),
        );
    }
    let relative = !Path::new(&target).is_absolute();
    let candidate = if relative {
        source_dir.join(&target)
    } else {
        PathBuf::from(&target)
    };
    let resolved = normpath(&candidate);
    if let Some(root) = active_scan_root() {
        let norm_root = normpath(&root);
        if normpath(source_dir).starts_with(&norm_root) && !resolved.starts_with(&norm_root) {
            return Ok(None);
        }
    }
    if wikilink
        && relative
        && !crate::inputs::is_file(&resolved)
        && let Some(root) = active_scan_root()
        && let Some(hit) = vault_lookup(&target, &root)?
    {
        return Ok(Some(normpath(&hit)));
    }
    Ok(Some(resolved))
}

pub fn code_span_mention(span: &str) -> Option<(Option<String>, Vec<String>)> {
    let text = strip(span);
    if text.is_empty() || text.contains(' ') {
        return None;
    }
    if let Some(c) = PATH_MENTION.captures(text) {
        return Some((
            Some(c[1].into()),
            c[2].split("::").map(str::to_owned).collect(),
        ));
    }
    // A source-file span (`graphify/build.py`) is a file citation: the path
    // and no names (Graphify 0.9.105, #4804).
    if !text.ends_with("()")
        && let Some(c) = FILE_SPAN.captures(text)
        && markdown_data::CODE_EXTENSIONS.contains(&format!(".{}", c[2].to_lowercase()).as_str())
    {
        return Some((Some(text.into()), vec![]));
    }
    if let Some(c) = BARE_MENTION.captures(text) {
        if text.contains('.') {
            let ext = format!(".{}", &c[1]);
            // Only code files are evidence for a bare mention; a document
            // name (`README.md`) is not a mention.
            if markdown_data::CODE_EXTENSIONS.contains(&ext.as_str()) {
                return Some((Some(text.into()), vec![]));
            }
            if markdown_data::DOC_EXTENSIONS.contains(&ext.as_str()) {
                return None;
            }
            return Some((
                None,
                text.trim_end_matches(['(', ')'])
                    .split('.')
                    .map(str::to_owned)
                    .collect(),
            ));
        }
        return Some((None, vec![c[1].into()]));
    }
    // `App\Services\Mailer` and `Mailer::send()`: split on `\` and `::` the
    // way the dotted form splits on `.` (Graphify 0.9.103, #4610).
    if NS_MENTION.is_match(text) {
        let is_call = text.ends_with("()");
        let body = text.strip_suffix("()").unwrap_or(text);
        let parts: Vec<String> = body
            .split("::")
            .flat_map(|part| part.split('\\'))
            .map(str::to_owned)
            .collect();
        // Only a non-call `Type::CONST` / `Type::class` names no node: an
        // uppercase `\`-namespace class (`App\API`) and a call
        // (`Type::member()`) are mentions (Graphify 0.9.105, #5093).
        if !is_call
            && parts.last().is_some_and(|last| {
                body.ends_with(&format!("::{last}")) && NS_NON_SYMBOL.is_match(last)
            })
        {
            return None;
        }
        return Some((None, parts));
    }
    None
}

struct Extraction {
    path: String,
    nodes: Vec<Value>,
    edges: Vec<Value>,
    calls: Vec<Value>,
    ids: HashSet<String>,
    mentions: HashSet<(String, Option<String>, Vec<String>)>,
    /// Page reference edges by target id: the index of the one edge kept
    /// per linked page, which declared predicates are stamped on.
    links: HashMap<String, usize>,
    /// `seeded_citations`: (section owner, cited path) pairs already recorded.
    citations: HashSet<(String, String)>,
}
impl Extraction {
    fn add_node(&mut self, id: &str, label: &str, line: usize, kind: &str) {
        if self.ids.insert(id.into()) {
            self.nodes.push(
                json!({"id":id,"label":label,"file_type":"document","node_kind":kind,
                "source_file":self.path,"source_location":format!("L{line}")}),
            );
        }
    }
    fn add_edge(
        &mut self,
        source: &str,
        target: &str,
        relation: &str,
        line: usize,
        target_file: Option<String>,
    ) {
        let mut edge = json!({"source":source,"target":target,"relation":relation,"confidence":"EXTRACTED",
            "source_file":self.path,"source_location":format!("L{line}"),"weight":1.0});
        if let Some(file) = target_file {
            edge["target_file"] = json!(file);
        }
        self.edges.push(edge);
    }
    /// `add_link`: a document link becomes a page `references` edge; a link
    /// to a source file is recorded as a file citation of `owner`, the section
    /// holding it, which the resolver turns into an edge when the file was
    /// scanned (Graphify 0.9.105, #4804).
    #[allow(clippy::too_many_arguments)]
    fn add_link(
        &mut self,
        file_id: &str,
        dir: &Path,
        raw: &str,
        line: usize,
        owner: &str,
        wiki: bool,
    ) -> crate::Result<()> {
        self.add_link_declared(file_id, dir, raw, line, owner, wiki, None)
    }
    /// [`Self::add_link`] with the predicate an author declared for a
    /// wikilink (`is_a:: [[Target]]`), stamped on the page's one
    /// `references` edge as `declared_predicates`, even when a plain link
    /// came first (Graphify 0.9.132, #6072).
    #[allow(clippy::too_many_arguments)]
    fn add_link_declared(
        &mut self,
        file_id: &str,
        dir: &Path,
        raw: &str,
        line: usize,
        owner: &str,
        wiki: bool,
        predicate: Option<&str>,
    ) -> crate::Result<()> {
        if let Some(resolved) = resolve_link(raw, dir, wiki, LinkExts::Citeable)? {
            let file = fsutil::path_string(&resolved);
            let parts = path_syntax::posix_parts(&file);
            let suffix = path_syntax::suffix(path_syntax::posix_name(&parts)).to_lowercase();
            if is_code_suffix(&suffix) {
                self.record_file_citation(file_id, dir, &resolved, line, owner, wiki);
                return Ok(());
            }
            let target = make_id([file.as_str()]);
            if target == file_id {
                return Ok(());
            }
            let at = match self.links.get(&target) {
                Some(at) => *at,
                None => {
                    let target_file = crate::inputs::is_file(&resolved).then_some(file);
                    self.add_edge(file_id, &target, "references", line, target_file);
                    let at = self.edges.len() - 1;
                    self.links.insert(target, at);
                    at
                }
            };
            if let Some(predicate) = predicate.filter(|p| !p.is_empty()) {
                let edge = &mut self.edges[at];
                if !edge["declared_predicates"].is_array() {
                    edge["declared_predicates"] = json!([]);
                }
                edge["declared_predicates"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"predicate": predicate, "source_location": format!("L{line}")}));
            }
        }
        Ok(())
    }
    /// `_record_file_citation`: a file citation of `owner`, the section
    /// holding it, which the resolver turns into an edge when the file was
    /// scanned (Graphify 0.9.105, #4804).
    fn record_file_citation(
        &mut self,
        file_id: &str,
        dir: &Path,
        resolved: &Path,
        line: usize,
        owner: &str,
        wiki: bool,
    ) {
        let cited = relpath(resolved, dir).replace('\\', "/");
        if !self.citations.insert((owner.into(), cited.clone())) {
            return;
        }
        self.calls.push(
            json!({"caller_nid":file_id,"evidence_owner":owner,"callee":"",
            "is_member_call":false,"language":"markdown","context":cited,"source_file":self.path,
            "source_location":format!("L{line}"),"path":cited,"file_link":true,"wikilink":wiki}),
        );
    }
    /// The inline, reference-style and wiki links of `text`, owned by `owner`.
    /// A same-page `[[#Heading]]` anchor is kept for after the walk, on
    /// behalf of `owner`. `body` is a line of prose: only there does a
    /// declaration (`is_a:: [[Target]]`) label the wikilink; in the
    /// frontmatter and in a heading's title it is a plain reference.
    #[allow(clippy::too_many_arguments)]
    fn scan_links(
        &mut self,
        file_id: &str,
        dir: &Path,
        text: &str,
        line: usize,
        owner: &str,
        body: bool,
        ref_defs: &HashMap<String, String>,
        pending_anchors: &mut Vec<(String, usize, String)>,
    ) -> crate::Result<()> {
        // Each backtracking pattern needs a literal the line may not have: an
        // inline link a `](`, a reference use a `][`, a wikilink a `[[`.
        // Without it no match (and no matching error) is possible, so the
        // pattern is not run.
        for c in INLINE.captures_iter(if text.contains("](") { text } else { "" }) {
            let c = c.map_err(|e| format!("Markdown inline-link pattern: {e}"))?;
            let target = c.get(1).or_else(|| c.get(2)).map_or("", |m| m.as_str());
            self.add_link(file_id, dir, target, line, owner, false)?;
        }
        for c in REF_LINK.captures_iter(if text.contains("][") { text } else { "" }) {
            let c = c.map_err(|e| format!("Markdown reference-use pattern: {e}"))?;
            let label = match c.get(2).map_or("", |m| m.as_str()) {
                "" => c.get(1).map_or("", |m| m.as_str()),
                label => label,
            };
            if let Some(target) = ref_defs.get(label) {
                self.add_link(file_id, dir, target, line, owner, false)?;
            }
        }
        for c in WIKI.captures_iter(if text.contains("[[") { text } else { "" }) {
            let c = c.map_err(|e| format!("Markdown wikilink pattern: {e}"))?;
            let page = c.get(1).map_or("", |m| m.as_str());
            let anchor = c.get(2).map_or("", |m| strip(m.as_str()));
            if strip(page).is_empty() && anchor.is_empty() {
                continue;
            }
            if !anchor.is_empty() && Self::is_same_page(file_id, dir, page)? {
                pending_anchors.push((anchor.to_owned(), line, owner.to_owned()));
                continue;
            }
            // Only a declaration at the start of the line labels the link.
            let start = c.get(0).map_or(0, |m| m.start());
            let predicate = body
                .then(|| PREDICATE.captures(&text[..start]))
                .flatten()
                .and_then(|p| p.get(1))
                .map(|p| p.as_str());
            self.add_link_declared(file_id, dir, page, line, owner, true, predicate)?;
        }
        // An embedded image is a file citation too, resolved against the
        // image-type nodes extracted from that file (Graphify 0.9.130,
        // #5887).
        for c in IMAGE.captures_iter(if text.contains("![") { text } else { "" }) {
            let c = c.map_err(|e| format!("Markdown image pattern: {e}"))?;
            let target = c.get(1).or_else(|| c.get(2)).map_or("", |m| m.as_str());
            if let Some(resolved) = resolve_link(target, dir, false, LinkExts::Images)? {
                self.record_file_citation(file_id, dir, &resolved, line, owner, false);
            }
        }
        Ok(())
    }
    /// A reference definition is not a use: a document definition keeps its
    /// page-level link edge, a source-file definition records nothing, only
    /// its uses carry section evidence (Graphify 0.9.105, #4804).
    fn ref_definition(
        &mut self,
        file_id: &str,
        dir: &Path,
        text: &str,
        line: usize,
    ) -> crate::Result<()> {
        if !text.contains("]:") {
            return Ok(());
        }
        let Some(c) = REF
            .captures(text)
            .map_err(|e| format!("Markdown reference-link pattern: {e}"))?
        else {
            return Ok(());
        };
        let target = c.get(2).or_else(|| c.get(3)).map_or("", |m| m.as_str());
        if target.is_empty() || is_code_file_link(target, dir)? {
            return Ok(());
        }
        self.add_link(file_id, dir, target, line, file_id, false)
    }
    /// Does `page` name this very file? An empty page name always does.
    fn is_same_page(file_id: &str, dir: &Path, page: &str) -> crate::Result<bool> {
        if strip(page).is_empty() {
            return Ok(true);
        }
        Ok(resolve_markdown_link(page, dir, true)?
            .is_some_and(|resolved| make_id([fsutil::path_string(&resolved).as_str()]) == file_id))
    }
    fn add_mentions(&mut self, owner: &str, text: &str, line: usize) -> crate::Result<()> {
        // A code span needs a backtick; without one the backtracking pattern
        // cannot match (or fail), so it is not run.
        if !text.contains('`') {
            return Ok(());
        }
        for found in CODE.captures_iter(text) {
            let c = found.map_err(|e| format!("Markdown code-span pattern: {e}"))?;
            let span = &c[2];
            if let Some((path, names)) = code_span_mention(span)
                && self
                    .mentions
                    .insert((owner.into(), path.clone(), names.clone()))
            {
                let mut call = json!({"caller_nid":owner,"callee":names.last().map_or("", String::as_str),"is_member_call":false,
                    "language":"markdown","context":strip(span),"source_file":self.path,"source_location":format!("L{line}")});
                if let Some(path) = path {
                    call["path"] = json!(path);
                }
                if names.len() > 1 {
                    call["qualifiers"] = json!(&names[..names.len() - 1]);
                }
                // A `\`/`::` chain's namespace root may map to the scan
                // directory (PSR-4 `App\`) with no path segment: the resolver
                // may drop leading qualifiers no candidate accounts for
                // (Graphify 0.9.103, #4610).
                if call.get("path").is_none() && NS_MENTION.is_match(strip(span)) {
                    call["ns_qualified"] = json!(true);
                }
                self.calls.push(call);
            }
        }
        Ok(())
    }
}

/// `_is_code_file_link`: `raw` resolves to a source file, not a document or
/// an asset.
fn is_code_file_link(raw: &str, dir: &Path) -> crate::Result<bool> {
    Ok(
        resolve_link(raw, dir, false, LinkExts::Citeable)?.is_some_and(|resolved| {
            let file = fsutil::path_string(&resolved);
            let parts = path_syntax::posix_parts(&file);
            is_code_suffix(&path_syntax::suffix(path_syntax::posix_name(&parts)).to_lowercase())
        }),
    )
}
/// The pre-scan of reference definitions, label to destination; a later
/// definition of a label replaces an earlier one, as upstream's dict does.
fn reference_definitions(lines: &[&str]) -> crate::Result<HashMap<String, String>> {
    let mut defs = HashMap::new();
    let mut in_fence = false;
    for text in lines {
        if strip(text).starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || !text.contains("]:") {
            continue;
        }
        if let Some(c) = REF
            .captures(text)
            .map_err(|e| format!("Markdown reference-link pattern: {e}"))?
        {
            let target = c.get(2).or_else(|| c.get(3)).map_or("", |m| m.as_str());
            if !target.is_empty() {
                defs.insert(c[1].to_owned(), target.to_owned());
            }
        }
    }
    Ok(defs)
}
pub fn extract_markdown(path: &Path) -> crate::Result<Value> {
    let source = match super::base::read_source_text(path, true) {
        Ok(source) => source,
        Err(error) => {
            return Ok(json!({"nodes":[],"edges":[],"error":io_compat::read_error(&error,path)}));
        }
    };
    let str_path = fsutil::path_string(path);
    let file_id = make_id([str_path.as_str()]);
    let stem = file_stem(path);
    let mut out = Extraction {
        path: str_path.clone(),
        nodes: vec![],
        edges: vec![],
        calls: vec![],
        ids: HashSet::new(),
        mentions: HashSet::new(),
        links: HashMap::new(),
        citations: HashSet::new(),
    };
    let lines: Vec<&str> = fsutil::split_lines(&source).collect();
    let (fm, body_start) = split_frontmatter(&lines);
    let frontmatter = security::sanitize_metadata(Some(&Value::Object(parse_frontmatter(fm))));
    let parts = path_syntax::posix_parts(&str_path);
    out.add_node(&file_id, path_syntax::posix_name(&parts), 1, "page");
    if !frontmatter.is_empty() {
        out.nodes[0]["frontmatter"] = Value::Object(frontmatter);
    }
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut headings: Vec<(usize, String)> = Vec::new();
    // Same-page heading anchors are resolved after the walk: the heading a
    // `[[#Setup]]` names may be declared further down (upstream PR #3450).
    let mut pending_anchors: Vec<(String, usize, String)> = Vec::new();
    // Reference definitions are read first, so a use may name a definition
    // further down; a run of three backticks toggles a fence here, as
    // upstream's pre-scan does (Graphify 0.9.105, #4806).
    let ref_defs = reference_definitions(&lines)?;
    // The open fence, by CommonMark rules (Graphify 0.9.97, #4787).
    let mut fence: Option<(char, usize)> = None;
    // Inside a multi-line `<!-- ... -->` block: no heading and no fence opens
    // there, so a commented-out section neither becomes a node nor ends the
    // section around it; its lines are still scanned as prose (Graphify
    // 0.9.132, #6167).
    let mut html_comment = false;
    for (offset, text) in lines.into_iter().enumerate() {
        let line = offset + 1;
        let mut comment_line = html_comment;
        if html_comment {
            if text.contains("-->") {
                html_comment = false;
            }
        } else {
            if let Some(open) = fence {
                if fence_closes(text, open) {
                    fence = None;
                }
                continue;
            }
            if let Some(open) = fence_open(text) {
                fence = Some(open);
                continue;
            }
            if offset >= body_start && html_comment_opens(text) {
                html_comment = true;
                comment_line = true;
            }
        }
        if offset < body_start {
            // Inside the frontmatter a leading `#` is a YAML comment; links
            // there are still real references, owned by the page.
            out.scan_links(
                &file_id,
                dir,
                text,
                line,
                &file_id,
                false,
                &ref_defs,
                &mut pending_anchors,
            )?;
            out.ref_definition(&file_id, dir, text, line)?;
            continue;
        }
        let heading = (!comment_line)
            .then(|| HEADING.captures(text))
            .flatten()
            .and_then(|c| {
                let title = HEADING_CLOSE.replace(strip(&c[2]), "").into_owned();
                (!title.is_empty()).then(|| (c[1].len(), title))
            });
        if let Some((level, title)) = heading {
            let title = title.as_str();
            let mut id = make_id([stem.as_str(), title]);
            if out.ids.contains(&id) {
                id = make_id([stem.as_str(), title, &line.to_string()]);
            }
            out.add_node(&id, title, line, "heading");
            while headings.last().is_some_and(|(depth, _)| *depth >= level) {
                headings.pop();
            }
            let parent = headings
                .last()
                .map(|(_, id)| id.clone())
                .unwrap_or_else(|| file_id.clone());
            out.add_edge(&parent, &id, "contains", line, None);
            headings.push((level, id.clone()));
            // Links in the heading itself belong to this heading (Graphify
            // 0.9.115, #4804).
            out.scan_links(
                &file_id,
                dir,
                title,
                line,
                &id,
                false,
                &ref_defs,
                &mut pending_anchors,
            )?;
            out.add_mentions(&id, title, line)?;
        } else {
            let owner = headings
                .last()
                .map(|(_, id)| id.clone())
                .unwrap_or_else(|| file_id.clone());
            out.scan_links(
                &file_id,
                dir,
                text,
                line,
                &owner,
                true,
                &ref_defs,
                &mut pending_anchors,
            )?;
            out.ref_definition(&file_id, dir, text, line)?;
            out.add_mentions(&owner, text, line)?;
        }
    }
    // Existence-gated like document links: an anchor naming no heading stays edge-free.
    let mut seen_anchor_pairs: HashSet<(String, String)> = HashSet::new();
    for (anchor, line, source) in pending_anchors {
        let heading = make_id([stem.as_str(), anchor.as_str()]);
        if !out.ids.contains(&heading) || heading == source {
            continue;
        }
        if !seen_anchor_pairs.insert((source.clone(), heading.clone())) {
            continue;
        }
        out.add_edge(&source, &heading, "references", line, None);
    }
    Ok(
        json!({"nodes":out.nodes,"edges":out.edges,"raw_calls":out.calls,"input_tokens":0,"output_tokens":0}),
    )
}

#[cfg(test)]
mod tests {
    use super::extract_markdown;

    #[test]
    fn wikilink_index_prunes_ignored_trees_and_applies_nested_file_rules() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(".graphicleignore"), "bigdata/\nprivate.md\n").unwrap();
        std::fs::create_dir_all(root.join("bigdata/.graphicleignore")).unwrap();
        // If the ignored tree is entered, its invalid ignore-file path fails
        // indexing. Pruning must happen before loading the child's rules.
        std::fs::write(root.join("bigdata/secret.md"), "secret").unwrap();
        std::fs::create_dir(root.join("notes")).unwrap();
        std::fs::write(root.join("notes/.gitignore"), "hidden.md\n").unwrap();
        for name in ["target.md", "private.md", "hidden.md"] {
            std::fs::write(root.join("notes").join(name), "# Fixture").unwrap();
        }
        let index = super::build_link_index(root).unwrap();
        assert_eq!(index.len(), 1);
        assert!(index.contains_key("target.md"));
    }

    fn triples(result: &serde_json::Value, relation: &str) -> Vec<(String, String)> {
        result["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["relation"] == relation)
            .map(|e| {
                (
                    e["source"].as_str().unwrap().into(),
                    e["target"].as_str().unwrap().into(),
                )
            })
            .collect()
    }

    #[test]
    fn same_page_heading_anchors_link_sections_and_page_anchors_keep_the_page() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("other.md"), "# Other\n\n## Sec\n").unwrap();
        let notes = dir.path().join("notes.md");
        std::fs::write(
            &notes,
            "# Intro\nsee [[#Setup]] and [[#Setup]] again, [[Other#Sec]], [[#Missing]], [[]] and [[|alias]]\n\n## Setup\n",
        )
        .unwrap();
        let result = extract_markdown(&notes).unwrap();
        let refs = triples(&result, "references");
        let other =
            super::make_id([super::fsutil::path_string(&dir.path().join("other.md")).as_str()]);
        let notes_id = super::make_id([super::fsutil::path_string(&notes).as_str()]);
        let heading = |label: &str| -> String {
            result["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|n| n["label"] == label)
                .map(|n| n["id"].as_str().unwrap().into())
                .unwrap()
        };
        assert_eq!(
            refs,
            [(notes_id, other), (heading("Intro"), heading("Setup"))]
        );
    }

    #[test]
    fn table_escaped_alias_pipe_is_not_part_of_the_wikilink_target() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("notes")).unwrap();
        std::fs::write(dir.path().join("notes/target.md"), "# T\n").unwrap();
        let plain = dir.path().join("plain.md");
        let escaped = dir.path().join("escaped.md");
        std::fs::write(&plain, "| [[notes/Target|Alias]] |\n").unwrap();
        std::fs::write(&escaped, "| [[notes/Target\\|Alias]] |\n").unwrap();
        let expected =
            super::make_id([
                super::fsutil::path_string(&dir.path().join("notes/Target.md")).as_str(),
            ]);
        for path in [&plain, &escaped] {
            let refs = triples(&extract_markdown(path).unwrap(), "references");
            assert_eq!(refs.len(), 1, "{path:?}: {refs:?}");
            assert_eq!(refs[0].1, expected, "{path:?}");
        }
    }
}
