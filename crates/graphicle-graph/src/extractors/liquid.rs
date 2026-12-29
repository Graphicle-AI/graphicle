// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/liquid.py
// Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/liquid.py
//! Shopify theme Liquid extractor (regex only, deterministic).
//!
//! Extracts the references a `.liquid` file of a Shopify theme makes to the
//! rest of the theme, so `affected` answers "who uses this snippet /
//! section / block":
//!
//! * `render` / `include 'x'` -> `snippets/x.liquid` (`imports`)
//! * `section 'x'` -> `sections/x.liquid`, `sections 'x'` -> `sections/x.json`
//! * `content_for 'block', type: 'x'` and `{% schema %}` `blocks[]` entries
//!   -> `blocks/x.liquid` (`imports`)
//! * `content_for 'blocks'` in a file whose schema lists `@theme` -> every
//!   public `blocks/*.liquid` not linked otherwise (`imports`, `INFERRED`)
//! * schema `presets[].blocks` -> existing `blocks/<type>.liquid`;
//!   `enabled_on` / `disabled_on` -> templates and section groups
//!   (`references`)
//! * `'x' | asset_url` / `asset_img_url` / `inline_asset_content` ->
//!   `assets/x[.liquid]`; `'a.b' | t` -> the default locale's key
//! * global, section and block settings, metafields, custom elements, CSS
//!   classes and the selectors of `{% stylesheet %}` and `.css.liquid`, the
//!   JavaScript symbols of `.js.liquid`.
//!
//! Gates, all fail-closed: a file is only analysed inside a theme root (the
//! nearest of its three parent folders holding `layout/theme.liquid`); a
//! static name whose file does not exist becomes an `AMBIGUOUS` edge to an
//! `unresolved` node (`ref_liquid_<kind>_...`); dynamic names, names with
//! `/`, `\` or `..`, and absolute asset names get nothing; text inside
//! `comment`, `doc`, `raw`, `stylesheet`, `javascript` and `{% # %}` is
//! ignored (lines still count it).
//!
//! Every path probed or read goes through [`crate::inputs`] (noted for the
//! rebuild's early stop, refused on another machine), and a target counts
//! only when its resolved path stays inside the resolved theme root.
//! Offsets are bytes; every blanking keeps the byte length.
use super::css::{blank, css_selector_id, css_selectors, is_word, selector_nodes_edges};
use crate::{fsutil, ids::make_id, inputs, regex_compat::compile};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

const THEME_ROOT_LEVELS: usize = 3;
const MAX_LOCALE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SCHEMA_DEPTH: usize = 32;
const MAX_INDEXED_FILES: usize = 4000;
const INDEXED_AREAS: [&str; 3] = ["sections", "blocks", "snippets"];
const THEME_LIQUID_DIRS: [&str; 5] = ["layout", "sections", "blocks", "snippets", "templates"];
/// Names the HTML Standard lists as hyphenated but never custom elements.
const RESERVED_ELEMENTS: [&str; 8] = [
    "annotation-xml",
    "color-profile",
    "font-face",
    "font-face-src",
    "font-face-uri",
    "font-face-format",
    "font-face-name",
    "missing-glyph",
];
const METAFIELD_OWNERS: [&str; 13] = [
    "product",
    "variant",
    "collection",
    "shop",
    "article",
    "page",
    "blog",
    "order",
    "customer",
    "company",
    "location",
    "market",
    "company_location",
];

static STMT_NAME: LazyLock<Regex> = LazyLock::new(|| compile(r"^\s*([A-Za-z_]\w*)"));
/// `\s*(['"])([^'"\n]*)\1` at the start.
static NAME_ARG: LazyLock<Regex> =
    LazyLock::new(|| compile(r#"^\s*(?:'([^'"\n]*)'|"([^'"\n]*)")"#));
/// `\btype\s*:\s*(['"])([^'"\n]*)\1`.
static BLOCK_TYPE: LazyLock<Regex> =
    LazyLock::new(|| compile(r#"\btype\s*:\s*(?:'([^'"\n]*)'|"([^'"\n]*)")"#));
/// A quoted literal directly piped into a filter; the filter name is checked
/// against [`FILTERS`] (upstream's `(?![\w])` after the name alternation).
static FILTER: LazyLock<Regex> =
    LazyLock::new(|| compile(r#"(?:'([^'"\n]+)'|"([^'"\n]+)")\s*\|\s*(\w+)"#));
const FILTERS: [&str; 5] = [
    "asset_url",
    "asset_img_url",
    "inline_asset_content",
    "t",
    "translate",
];
const ASSET_FILTERS: [&str; 3] = ["asset_url", "asset_img_url", "inline_asset_content"];
static JSON_COMMENT: LazyLock<Regex> =
    LazyLock::new(|| compile(r#"(?s)"(?:[^"\\\n]|\\.)*"|//[^\n]*|/\*.*?\*/"#));
static ID_PROP: LazyLock<Regex> = LazyLock::new(|| compile(r#""id"\s*:\s*"([^"\\\n]+)""#));
static KEY_PROP: LazyLock<Regex> =
    LazyLock::new(|| compile(r#""key"\s*:\s*"((?:[^"\\\n]|\\.)*)""#));
/// `settings.x`, `section.settings.x`, `block.settings.x` and their `['x']`
/// forms; the look-behinds `(?<![\w.])(?<!t:)` are checked by hand.
static SETTING_USE: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        r#"(section\.settings|block\.settings|settings)(?:\.([A-Za-z_]\w*)|\[\s*(?:'([\w-]+)'|"([\w-]+)")\s*\])"#,
    )
});
/// `<var>.metafields.<ns>.<key>` and `[<var>.]metafields['<ns>']['<key>']`.
static METAFIELD_USE: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        r#"\b(\w+)\.metafields\.(\w+)\.(\w+)|(?:\b(\w+)\.)?metafields\[['"]([\w-]+)['"]\]\[['"]([\w-]+)['"]\]"#,
    )
});
/// `<name` and `is="name"` (custom element uses); the look-around
/// `(?![\w.-])` after a tag name and `(?<![\w-])` before `is` are checked
/// by hand. Separators are never part of a segment, so this stays linear.
static CE_USE: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        r#"<([a-z][a-z0-9_.]*(?:-[a-z0-9_.]+)+)|is\s*=\s*(?:"([a-z][a-z0-9_.]*(?:-[a-z0-9_.]+)+)"|'([a-z][a-z0-9_.]*(?:-[a-z0-9_.]+)+)')"#,
    )
});
static CE_DEFINE: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        r#"customElements\s*\.\s*define\s*\(\s*(?:'([a-z][\w.]*(?:-[\w.]*)+)'|"([a-z][\w.]*(?:-[\w.]*)+)")"#,
    )
});
static JAVASCRIPT_OPEN: LazyLock<Regex> = LazyLock::new(|| compile(r"\{%-?\s*javascript\s*-?%\}"));
static STYLESHEET_OPEN: LazyLock<Regex> = LazyLock::new(|| compile(r"\{%-?\s*stylesheet\s*-?%\}"));
/// `class="…"` / `class='…'`; the look-behind `(?<![\w-])` (no
/// `data-class`) is checked by hand.
static CLASS_ATTR: LazyLock<Regex> =
    LazyLock::new(|| compile(r#"class\s*=\s*(?:"([^"]*)"|'([^']*)')"#));
static CLASS_NAME: LazyLock<Regex> = LazyLock::new(|| compile(r"^[A-Za-z_-][\w:/.%-]*$"));
static END_TAG: LazyLock<Regex> = LazyLock::new(|| compile(r"\{%-?\s*(\w+)"));
static JS_NOISE: LazyLock<Regex> = LazyLock::new(|| {
    compile(r#"(?s)//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|`(?:\\.|[^`\\])*`"#)
});

fn path_str(path: &Path) -> String {
    fsutil::path_string(path)
}
fn file_id(path: &Path) -> String {
    make_id([path_str(path).as_str()])
}
fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}
fn stem_of(path: &Path) -> String {
    path.file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}
fn count_nl(text: &str, start: usize, end: usize) -> usize {
    text.as_bytes()[start.min(end)..end]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
}
/// Python's `text[a:b]`: empty when `a >= b`.
fn py_slice(text: &str, a: usize, b: usize) -> &str {
    if a >= b {
        ""
    } else {
        &text[a..b.min(text.len())]
    }
}
/// The next character boundary after `at`.
fn next_char(text: &str, at: usize) -> usize {
    at + text[at..].chars().next().map_or(1, char::len_utf8)
}
fn first_group<'t>(c: &regex::Captures<'t>, groups: &[usize]) -> Option<regex::Match<'t>> {
    groups.iter().find_map(|&g| c.get(g))
}

/// The newline offsets of a text: the line of many offsets in it without
/// counting from the start each time (which is quadratic on a large file).
struct LineIndex(Vec<usize>);
impl LineIndex {
    fn new(text: &str) -> Self {
        Self(text.match_indices('\n').map(|(i, _)| i).collect())
    }
    /// `count_nl(text, 0, offset)`.
    fn before(&self, offset: usize) -> usize {
        self.0.partition_point(|&n| n < offset)
    }
}

/// [`find_end_tag`] over one text, remembering each name's last answer: the
/// next closing tag of a name from any offset up to it is the same one, and
/// none from one offset means none from any later one. Without it every
/// unclosed opener (`{% schema %}`, `{% raw %}`, ...) searched to the end of
/// the file again, quadratic in the number of openers.
struct EndTags<'s> {
    src: &'s str,
    found: HashMap<String, (usize, Option<(usize, usize)>)>,
}
impl<'s> EndTags<'s> {
    fn new(src: &'s str) -> Self {
        Self {
            src,
            found: HashMap::new(),
        }
    }
    fn find(&mut self, start: usize, name: &str) -> Option<(usize, usize)> {
        if let Some(&(from, answer)) = self.found.get(name)
            && start >= from
            && answer.is_none_or(|(at, _)| start <= at)
        {
            return answer;
        }
        let answer = find_end_tag(self.src, start, name);
        self.found.insert(name.to_string(), (start, answer));
        answer
    }
}

/// Every occurrence in `text` of each of `needles`, JSON strings that start
/// with `"t:` (`(offset, needle index)`, by offset), as a substring search
/// per needle finds them, in time linear in `text` and the needles.
///
/// A needle ends at its first unescaped `"`, so an occurrence starting at
/// offset `s` ends where a scan from `s + 1` that steps over `\x` pairs
/// first meets a `"`. Scans from different `"t:` offsets that meet at one
/// offset go on together, so one pass finds each scan's end; the scans
/// that end at one `"` all started after the previous scan ended, and the
/// needles among them are found by walking back from that `"` through a
/// trie of the reversed needles, never further back than the first of
/// them.
fn json_string_hits(text: &str, needles: &[String]) -> Vec<(usize, usize)> {
    const OPEN: &[u8] = b"\"t:";
    let bytes = text.as_bytes();
    let mut out = vec![];
    if needles.is_empty() {
        return out;
    }
    // The trie of reversed needles: node 0 is the root.
    let mut edges: HashMap<(usize, u8), usize> = HashMap::new();
    let mut ends: HashMap<usize, usize> = HashMap::new();
    let mut nodes = 1;
    for (index, needle) in needles.iter().enumerate() {
        let mut node = 0;
        for &b in needle.as_bytes().iter().rev() {
            node = *edges.entry((node, b)).or_insert_with(|| {
                nodes += 1;
                nodes - 1
            });
        }
        ends.entry(node).or_insert(index);
    }
    // Starts of the scans running together, and the offset they are at.
    let mut group: Vec<usize> = vec![];
    let mut i = 0;
    while i < bytes.len() {
        if group.is_empty() {
            let Some(p) = text[i..].find("\"t:") else {
                break;
            };
            group.push(i + p);
            i += p + 1;
            continue;
        }
        match bytes[i] {
            b'\\' => {
                // The pair `\x`: a scan from an `x` that opens a needle
                // continues from the same offset as these.
                if bytes[i + 1..].starts_with(OPEN) {
                    group.push(i + 1);
                }
                i += 2;
            }
            b'"' => {
                // These scans end here: the needles among them.
                let (first, mut node) = (group[0], 0);
                let mut at = i;
                let mut found = vec![];
                while let Some(&next) = edges.get(&(node, bytes[at])) {
                    node = next;
                    if let Some(&index) = ends.get(&node)
                        && group.binary_search(&at).is_ok()
                    {
                        found.push((at, index));
                    }
                    if at == first {
                        break;
                    }
                    at -= 1;
                }
                out.extend(found.into_iter().rev());
                group.clear();
                // The `"` may open a needle itself.
                if bytes[i..].starts_with(OPEN) {
                    group.push(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    out
}

/// `_find_theme_root`: the nearest of a file's three parent folders that
/// holds `layout/theme.liquid`. During a scan, only folders inside its
/// bound ([`scan_bound`]) are probed (upstream also looks above it), so a
/// theme folder outside is never read. A scan with no bound keeps
/// upstream's three levels. A `layout/theme.liquid` that is a link out of
/// its folder does not count.
pub fn find_theme_root(path: &Path) -> Option<PathBuf> {
    let bound = scan_bound(path);
    path.ancestors()
        .skip(1)
        .take(THEME_ROOT_LEVELS)
        .take_while(|parent| {
            bound.as_deref().is_none_or(|bound| {
                fsutil::resolve_missing(parent).is_ok_and(|real| real.starts_with(bound))
            })
        })
        .find(|parent| {
            let marker = parent.join("layout").join("theme.liquid");
            inside(parent, &marker) && inputs::is_file(&marker)
        })
        .map(Path::to_path_buf)
}

/// Which bound comes first when a file lies both in an extraction root its
/// caller named and in a repository: `false` stops the theme search at the
/// named root; `true` lets it climb to the repository's root (a theme
/// folder above the named subfolder is found), and only outside any
/// repository does the named root bound it.
const REPOSITORY_BEFORE_NAMED_ROOT: bool = true;

/// The resolved folder a theme root must lie in for `path`: the extraction
/// root that the caller of this thread's extraction named
/// ([`fsutil::name_root`]) when `path` lies in it, and the version-control
/// root of the scan `path` lies in ([`fsutil::scan_root_holding`]), in the
/// order [`REPOSITORY_BEFORE_NAMED_ROOT`] sets; `None` with neither. Paths
/// and roots match as spelled or with links resolved. Only the folders
/// above `path` are searched, so its folder is what is resolved: a file
/// that cannot itself be resolved (a link loop, a link to another machine)
/// is bounded as any other file there. The repository is cached per scan
/// root until a scan begins or ends.
fn scan_bound(path: &Path) -> Option<PathBuf> {
    let lexical = crate::detect_ignore::absolute_lexical(path);
    let real = match (lexical.parent(), lexical.file_name()) {
        (Some(folder), Some(name)) => fsutil::resolve_missing(folder)
            .ok()
            .map(|folder| folder.join(name)),
        _ => fsutil::resolve_missing(&lexical).ok(),
    };
    let named = fsutil::named_root().filter(|named| named.holds(&lexical, real.as_deref()));
    let repository = || {
        let scan = fsutil::scan_root_holding(&lexical, real.as_deref())
            .or_else(|| named.as_ref().map(|named| named.spelled.clone()))?;
        repository_of(scan)
    };
    let named = named.as_ref().map(|named| named.resolved.clone());
    if REPOSITORY_BEFORE_NAMED_ROOT {
        repository().or(named)
    } else {
        named.or_else(repository)
    }
}

/// The version-control root of `scan` (a scan root), cached until a scan
/// begins or ends.
fn repository_of(scan: PathBuf) -> Option<PathBuf> {
    type Bounds = HashMap<PathBuf, (u64, Option<PathBuf>)>;
    static BOUNDS: LazyLock<Mutex<Bounds>> = LazyLock::new(Mutex::default);
    let generation = fsutil::scan_generation();
    if let Some((at, found)) = BOUNDS.lock().unwrap_or_else(|e| e.into_inner()).get(&scan)
        && *at == generation
    {
        return found.clone();
    }
    let found = crate::detect_ignore::find_vcs_root(&scan);
    BOUNDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(scan, (generation, found.clone()));
    found
}

/// True for a bare file-name component: no separators, no `..`, not empty.
pub fn safe_component(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.contains('\0')
}

/// True for a relative asset name that cannot leave `assets/`.
fn safe_asset(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['/', '\\'])
        && !name.contains('\\')
        && !name.contains("..")
        && !name.contains('\0')
}

/// `_inside`: the resolved `target` lies in the resolved `root`. A path that
/// cannot be resolved (refused, on another machine) is outside.
fn inside(root: &Path, target: &Path) -> bool {
    use super::resolution_paths::resolve_cached;
    match (resolve_cached(root), resolve_cached(target)) {
        (Ok(root), Ok(target)) => target.starts_with(root),
        _ => false,
    }
}

/// `_strip_json_comments`: blank `//` and `/* */` comments outside strings,
/// keeping newlines so line numbers survive.
pub fn strip_json_comments(text: &str) -> String {
    JSON_COMMENT
        .replace_all(text, |c: &regex::Captures<'_>| {
            super::base::checkpoint();
            let m = &c[0];
            if m.starts_with('"') {
                m.to_string()
            } else {
                blank(m)
            }
        })
        .into_owned()
}

/// A theme file's text, noted as read; `None` when it cannot be read or
/// its resolved path (a link) leaves the theme root (upstream reads it).
fn read_text(root: &Path, path: &Path) -> Option<String> {
    if !inside(root, path) {
        return None;
    }
    inputs::content(path);
    super::base::read_source_text(path, false).ok()
}

/// `(mtime, size)` of a file, the change test of the per-file caches.
fn stamp(path: &Path) -> Option<(u128, u64)> {
    let meta = fsutil::local_metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some((mtime, meta.len()))
}

/// `_read_theme_json`: parsed JSON (comments allowed) when the file is small
/// enough and valid.
fn read_theme_json(root: &Path, path: &Path) -> Option<Value> {
    if !inside(root, path) || !inputs::is_file(path) || stamp(path)?.1 > MAX_LOCALE_BYTES {
        return None;
    }
    serde_json::from_str(&strip_json_comments(&read_text(root, path)?)).ok()
}

/// `folder/*<suffix>` sorted by name, without links to another machine; a
/// folder that is not a local folder inside `root` (resolved) lists
/// nothing, and is not looked at.
fn glob_suffix(root: &Path, folder: &Path, suffix: &str) -> Vec<PathBuf> {
    if !inside(root, folder) || !inputs::is_dir(folder) {
        return vec![];
    }
    inputs::listing(folder);
    let Ok(entries) = std::fs::read_dir(folder) else {
        return vec![];
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| !fsutil::entry_points_remote(e))
        .filter(|e| e.file_name().to_string_lossy().ends_with(suffix))
        .map(|e| folder.join(e.file_name()))
        .collect();
    out.sort();
    out
}

type Stamped<T> = HashMap<(PathBuf, PathBuf), ((u128, u64), Option<Arc<T>>)>;

/// A per-file cache keyed `(theme root, file)` and checked by `(mtime,
/// size)`; the file is noted as read on every use, cached or not.
fn cached<T>(
    cache: &Mutex<Stamped<T>>,
    root: &Path,
    path: &Path,
    build: impl FnOnce() -> Option<T>,
) -> Option<Arc<T>> {
    // Only a file inside the theme root is probed or read.
    if !inside(root, path) || !inputs::is_file(path) {
        return None;
    }
    inputs::content(path);
    let stamp = stamp(path)?;
    let key = (root.to_path_buf(), path.to_path_buf());
    if let Some((at, value)) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key)
        && *at == stamp
    {
        return value.clone();
    }
    let value = build().map(Arc::new);
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, (stamp, value.clone()));
    value
}

/// Setting ids with the line of their `"id"`, in upstream's order (as the
/// scan of the file found them, then any it did not find).
pub type SettingIds = Vec<(String, usize)>;
static SETTINGS_CACHE: LazyLock<Mutex<Stamped<SettingIds>>> = LazyLock::new(Mutex::default);
static LOCALE_CACHE: LazyLock<Mutex<Stamped<Value>>> = LazyLock::new(Mutex::default);
static METAFIELD_CACHE: LazyLock<Mutex<Stamped<Metafields>>> = LazyLock::new(Mutex::default);

/// `_settings_schema`: global setting id -> line of its `"id"` in
/// `config/settings_schema.json`; `None` if absent or hostile.
pub fn settings_schema(root: &Path) -> Option<Arc<SettingIds>> {
    let path = root.join("config").join("settings_schema.json");
    cached(&SETTINGS_CACHE, root, &path, || {
        let data = read_theme_json(root, &path)?;
        let mut found = BTreeSet::new();
        let mut stack = vec![&data];
        while let Some(node) = stack.pop() {
            match node {
                Value::Object(map) => {
                    if let Some(sid) = map.get("id").and_then(Value::as_str)
                        && map.contains_key("type")
                    {
                        found.insert(sid.to_string());
                    }
                    stack.extend(map.values());
                }
                Value::Array(items) => stack.extend(items),
                _ => {}
            }
        }
        let text = strip_json_comments(&read_text(root, &path).unwrap_or_default());
        let lines = LineIndex::new(&text);
        let mut ids: SettingIds = vec![];
        let mut listed = HashSet::new();
        for m in ID_PROP.captures_iter(&text) {
            if found.contains(&m[1]) && listed.insert(m[1].to_string()) {
                ids.push((
                    m[1].to_string(),
                    lines.before(m.get(0).unwrap().start()) + 1,
                ));
            }
        }
        for sid in found {
            if listed.insert(sid.clone()) {
                ids.push((sid, 1));
            }
        }
        Some(ids)
    })
}

/// `_default_locale`: the parsed `locales/<*suffix>` file when exactly one
/// exists.
/// A default locale file and its parsed content, when there is exactly one.
type Locale = Option<(PathBuf, Arc<Value>)>;

fn default_locale(root: &Path, suffix: &str) -> Locale {
    let candidates = glob_suffix(root, &root.join("locales"), suffix);
    let [locale] = candidates.as_slice() else {
        return None;
    };
    let data = cached(&LOCALE_CACHE, root, locale, || {
        let data = read_theme_json(root, locale)?;
        data.is_object().then_some(data)
    })?;
    Some((locale.clone(), data))
}

fn has_key(locale: &Value, key: &str) -> bool {
    let mut node = locale;
    for part in key.split('.') {
        match node.as_object().and_then(|m| m.get(part)) {
            Some(next) => node = next,
            None => return false,
        }
    }
    node.is_string() || node.is_object()
}

#[derive(Clone)]
struct MetafieldDef {
    name: String,
    kind: String,
    line: usize,
}
type Metafields = BTreeMap<(String, String, String), MetafieldDef>;

fn truthy(value: Option<&Value>) -> Option<&Value> {
    value.filter(|v| crate::build::truthy(v))
}

fn py_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

/// `_metafield_defs`: definitions of `.shopify/metafields.json` keyed
/// `(owner, namespace, key)`; `None` if absent or hostile.
fn metafield_defs(root: &Path) -> Option<Arc<Metafields>> {
    let path = root.join(".shopify").join("metafields.json");
    cached(&METAFIELD_CACHE, root, &path, || {
        let Value::Object(data) = read_theme_json(root, &path)? else {
            return None;
        };
        let text = strip_json_comments(&read_text(root, &path).unwrap_or_default());
        let newlines = LineIndex::new(&text);
        let lines: Vec<(String, usize)> = KEY_PROP
            .captures_iter(&text)
            .map(|m| {
                (
                    m[1].to_string(),
                    newlines.before(m.get(0).unwrap().start()) + 1,
                )
            })
            .collect();
        let mut defs = Metafields::new();
        let mut index = 0;
        for (owner, entries) in &data {
            let Some(entries) = entries.as_array() else {
                continue;
            };
            for entry in entries {
                let (Some(key), Some(ns)) = (
                    entry.get("key").and_then(Value::as_str),
                    entry.get("namespace").and_then(Value::as_str),
                ) else {
                    continue;
                };
                if !entry.is_object() {
                    continue;
                }
                let at = lines
                    .get(index)
                    .filter(|(raw, _)| raw == key)
                    .map_or(1, |(_, line)| *line);
                index += 1;
                let kind = match entry.get("type") {
                    Some(Value::Object(t)) => truthy(t.get("name")).map(py_str).unwrap_or_default(),
                    _ => String::new(),
                };
                defs.entry((owner.clone(), ns.to_string(), key.to_string()))
                    .or_insert(MetafieldDef {
                        name: truthy(entry.get("name")).map(py_str).unwrap_or_default(),
                        kind,
                        line: at,
                    });
            }
        }
        Some(defs)
    })
}

/// `setting_node`: the node of global setting `sid`; shared by the Liquid
/// and the settings-schema extractors.
pub fn setting_node(root: &Path, sid: &str, line: usize) -> Value {
    json!({
        "id": make_id(["liquid_setting", path_str(root).as_str(), sid]),
        "label": format!("settings.{sid}"), "file_type": "concept",
        "source_file": path_str(&root.join("config").join("settings_schema.json")),
        "source_location": format!("L{line}"),
    })
}

/// One step of a schema path: a key or a list index.
#[derive(Clone, PartialEq)]
enum Step {
    Key(String),
    Index(usize),
}

/// `_schema_setting_ids`: setting ids of a `{% schema %}`: `settings[]` and,
/// per `blocks[]` entry, its `settings[]`; id -> line. Walks `data` in
/// source order alongside the `"id"` occurrences of `body`.
fn schema_setting_ids(
    data: &Map<String, Value>,
    body: &str,
    first_line: usize,
) -> (BTreeMap<String, usize>, Vec<BTreeMap<String, usize>>) {
    let mut matches: Vec<(String, usize)> = vec![];
    let (mut pos, mut line) = (0, 0);
    for m in ID_PROP.captures_iter(body) {
        let start = m.get(0).unwrap().start();
        line += count_nl(body, pos, start);
        pos = start;
        matches.push((m[1].to_string(), first_line + line));
    }
    let mut first_of: HashMap<&str, usize> = HashMap::new();
    for (sid, at) in &matches {
        first_of.entry(sid).or_insert(*at);
    }
    let mut own = BTreeMap::new();
    let mut per_block: Vec<BTreeMap<String, usize>> = match data.get("blocks") {
        Some(Value::Array(blocks)) => vec![BTreeMap::new(); blocks.len()],
        _ => vec![],
    };
    let mut counter = 0;
    struct Walk<'a> {
        matches: &'a [(String, usize)],
        first_of: &'a HashMap<&'a str, usize>,
        first_line: usize,
        own: &'a mut BTreeMap<String, usize>,
        per_block: &'a mut Vec<BTreeMap<String, usize>>,
        counter: &'a mut usize,
    }
    fn walk(w: &mut Walk<'_>, node: &Value, path: &mut Vec<Step>, depth: usize) {
        if depth > MAX_SCHEMA_DEPTH {
            return;
        }
        match node {
            Value::Object(map) => {
                for (key, value) in map {
                    if key == "id"
                        && let Some(value) = value.as_str()
                    {
                        let index = *w.counter;
                        *w.counter += 1;
                        let at = match w.matches.get(index) {
                            Some((sid, at)) if sid == value => *at,
                            _ => w.first_of.get(value).copied().unwrap_or(w.first_line),
                        };
                        if !map.contains_key("type") {
                            continue;
                        }
                        let key_at =
                            |i: usize, k: &str| matches!(path.get(i), Some(Step::Key(x)) if x == k);
                        if path.len() == 2 && key_at(0, "settings") {
                            w.own.entry(value.to_string()).or_insert(at);
                        } else if path.len() == 4
                            && key_at(0, "blocks")
                            && key_at(2, "settings")
                            && let Some(Step::Index(i)) = path.get(1)
                            && *i < w.per_block.len()
                        {
                            w.per_block[*i].entry(value.to_string()).or_insert(at);
                        }
                    } else {
                        path.push(Step::Key(key.clone()));
                        walk(w, value, path, depth + 1);
                        path.pop();
                    }
                }
            }
            Value::Array(items) => {
                for (i, value) in items.iter().enumerate() {
                    path.push(Step::Index(i));
                    walk(w, value, path, depth + 1);
                    path.pop();
                }
            }
            _ => {}
        }
    }
    let mut w = Walk {
        matches: &matches,
        first_of: &first_of,
        first_line,
        own: &mut own,
        per_block: &mut per_block,
        counter: &mut counter,
    };
    walk(&mut w, &Value::Object(data.clone()), &mut vec![], 0);
    (own, per_block)
}

/// What the settings resolver needs from one theme file: its schema ids and
/// the theme blocks it places.
struct FileInfo {
    path: PathBuf,
    own: BTreeMap<String, usize>,
    block_ids: Vec<BTreeMap<String, usize>>,
    static_blocks: BTreeSet<String>,
}

/// Settings and render graph of a theme's sections, blocks and snippets,
/// built once per root until one of them changes.
#[derive(Default)]
struct ThemeIndex {
    /// Theme-relative path (`sections/x.liquid`) -> info; the areas are
    /// indexed in order and each sorted, so the map's order is theirs.
    files: BTreeMap<String, Arc<FileInfo>>,
    /// `snippets/x.liquid` -> the files that render it.
    callers: HashMap<String, BTreeSet<String>>,
}

impl ThemeIndex {
    /// Sections that place theme block `name` statically.
    fn parents_of_block(&self, name: &str) -> Vec<Arc<FileInfo>> {
        self.files
            .iter()
            .filter(|(rel, info)| rel.starts_with("sections/") && info.static_blocks.contains(name))
            .map(|(_, info)| info.clone())
            .collect()
    }
    /// Every file that renders `rel`, directly or through other snippets, in
    /// sorted order.
    fn callers_closure(&self, rel: &str) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut todo = vec![rel.to_string()];
        while let Some(next) = todo.pop() {
            for caller in self.callers.get(&next).into_iter().flatten() {
                if seen.insert(caller.clone()) {
                    todo.push(caller.clone());
                }
            }
        }
        seen.into_iter().collect()
    }
}

type Signature = Vec<(String, (u128, u64))>;
/// A per-root index, kept with the signature of the files it was built from.
type RootCache<T> = Mutex<HashMap<PathBuf, (Signature, Arc<T>)>>;
static THEME_INDEX: LazyLock<RootCache<ThemeIndex>> = LazyLock::new(Mutex::default);

/// `_signature`: `(path, (mtime, size))` of every file, sorted; each file is
/// noted as read, as the index built from them reads it.
fn signature(files: &[PathBuf]) -> Signature {
    let mut out: Signature = files
        .iter()
        .filter_map(|f| {
            inputs::content(f);
            stamp(f).map(|s| (path_str(f), s))
        })
        .collect();
    out.sort();
    out
}

fn theme_relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .map(fsutil::rel_string)
        .unwrap_or_default()
}

/// `_theme_index`: index of `sections/`, `blocks/` and `snippets/` Liquid
/// files, cached per root until one changes.
fn theme_index(root: &Path) -> Arc<ThemeIndex> {
    let mut files = vec![];
    for area in INDEXED_AREAS {
        let folder = root.join(area);
        if inside(root, &folder) && inputs::is_dir(&folder) {
            files.extend(
                glob_suffix(root, &folder, ".liquid")
                    .into_iter()
                    .take(MAX_INDEXED_FILES),
            );
        }
    }
    // A link to a file outside the theme is neither stamped nor read.
    files.retain(|f| inside(root, f));
    let sig = signature(&files);
    if let Some((at, index)) = THEME_INDEX
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(root)
        && *at == sig
    {
        return index.clone();
    }
    let mut index = ThemeIndex::default();
    for f in &files {
        if !inputs::is_file(f) {
            continue;
        }
        let Some(text) = read_text(root, f) else {
            continue;
        };
        let mut collector = Collector::new(f, root);
        collector.want_html = false;
        scan(&text, &mut collector);
        let rel = theme_relative(root, f);
        for edge in &collector.edges {
            let target = edge["target_file"].as_str().unwrap_or("");
            if !target.is_empty()
                && edge["relation"] == "imports"
                && edge["confidence"] == "EXTRACTED"
                && Path::new(target)
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|n| n == "snippets")
            {
                index
                    .callers
                    .entry(format!("snippets/{}", name_of(Path::new(target))))
                    .or_default()
                    .insert(rel.clone());
            }
        }
        index.files.insert(
            rel,
            Arc::new(FileInfo {
                path: f.clone(),
                own: collector.own_settings,
                block_ids: collector.block_settings,
                static_blocks: collector.static_blocks,
            }),
        );
    }
    let index = Arc::new(index);
    THEME_INDEX
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(root.to_path_buf(), (sig, index.clone()));
    index
}

/// A schema declaration a setting use resolves to: `(file, id parts, line)`.
type Hit = (PathBuf, Vec<String>, usize);

/// `_snippet_hits`: schema declarations of `sid` reachable from the files
/// that render a snippet (directly or transitively).
fn snippet_hits(index: &ThemeIndex, callers: &[String], scope: &str, sid: &str) -> Vec<Hit> {
    let mut hits = vec![];
    let mut sections: Vec<(String, Arc<FileInfo>)> = vec![];
    let add = |sections: &mut Vec<(String, Arc<FileInfo>)>, rel: String, info: Arc<FileInfo>| {
        if !sections.iter().any(|(r, _)| *r == rel) {
            sections.push((rel, info));
        }
    };
    for rel in callers {
        let Some(info) = index.files.get(rel) else {
            continue;
        };
        if rel.starts_with("sections/") {
            add(&mut sections, rel.clone(), info.clone());
        } else if rel.starts_with("blocks/") {
            if scope == "block" {
                if let Some(at) = info.own.get(sid) {
                    hits.push((info.path.clone(), vec!["block".into()], *at));
                }
            } else {
                for parent in index.parents_of_block(&stem_of(Path::new(rel))) {
                    let rel = format!("sections/{}", name_of(&parent.path));
                    add(&mut sections, rel, parent);
                }
            }
        }
    }
    for (_, info) in sections {
        if scope == "section" {
            if let Some(at) = info.own.get(sid) {
                hits.push((info.path.clone(), vec!["section".into()], *at));
            }
        } else {
            for (i, d) in info.block_ids.iter().enumerate() {
                if let Some(at) = d.get(sid) {
                    hits.push((info.path.clone(), vec!["block".into(), i.to_string()], *at));
                }
            }
        }
    }
    hits
}

/// `_Collector`: accumulates nodes and de-duplicated edges for one file, in
/// source order.
pub(crate) struct Collector {
    path: PathBuf,
    pub(crate) root: PathBuf,
    pub(crate) file_id: String,
    pub(crate) nodes: Vec<Value>,
    pub(crate) edges: Vec<Value>,
    node_ids: HashSet<String>,
    probe: HashMap<PathBuf, &'static str>,
    seen: HashSet<(String, String, usize)>,
    locale: Option<Locale>,
    schema_locale: Option<Locale>,
    settings: Option<Option<Arc<SettingIds>>>,
    metafields: Option<Option<Arc<Metafields>>>,
    /// `(section|block, setting id, line)` resolved after the schema.
    pending: Vec<(String, String, usize)>,
    own_settings: BTreeMap<String, usize>,
    block_settings: Vec<BTreeMap<String, usize>>,
    static_blocks: BTreeSet<String>,
    /// The first static `content_for 'blocks'`.
    blocks_line: Option<usize>,
    /// The schema's `blocks` lists `@theme`.
    accepts_theme: bool,
    defines: Option<Arc<BTreeMap<String, (PathBuf, usize)>>>,
    /// The settings index scans many files and has no use for HTML uses.
    want_html: bool,
}

impl Collector {
    pub(crate) fn new(path: &Path, root: &Path) -> Self {
        let file_id = file_id(path);
        Self {
            path: path.to_path_buf(),
            root: root.to_path_buf(),
            nodes: vec![json!({
                "id": file_id, "label": name_of(path), "file_type": "code",
                "source_file": path_str(path), "source_location": null,
            })],
            edges: vec![],
            node_ids: HashSet::from([file_id.clone()]),
            file_id,
            probe: HashMap::new(),
            seen: HashSet::new(),
            locale: None,
            schema_locale: None,
            settings: None,
            metafields: None,
            pending: vec![],
            own_settings: BTreeMap::new(),
            block_settings: vec![],
            static_blocks: BTreeSet::new(),
            blocks_line: None,
            accepts_theme: false,
            defines: None,
            want_html: true,
        }
    }

    fn edge(
        &self,
        target: &str,
        relation: &str,
        confidence: &str,
        score: f64,
        line: usize,
    ) -> Value {
        json!({
            "source": self.file_id, "target": target, "relation": relation,
            "confidence": confidence, "confidence_score": score,
            "source_file": path_str(&self.path), "source_location": format!("L{line}"),
            "weight": 1.0,
        })
    }

    /// INFERRED `imports` to every public `blocks/*.liquid` when
    /// `content_for 'blocks'` meets a schema that accepts `@theme`.
    fn inferred_theme_blocks(&mut self) {
        let Some(line) = self.blocks_line.filter(|_| self.accepts_theme) else {
            return;
        };
        let folder = self.root.join("blocks");
        if !inside(&self.root, &folder) || !inputs::is_dir(&folder) {
            return;
        }
        let linked: HashSet<String> = self
            .edges
            .iter()
            .filter_map(|e| e["target_file"].as_str().filter(|s| !s.is_empty()))
            .map(str::to_string)
            .collect();
        for block in glob_suffix(&self.root, &folder, ".liquid")
            .into_iter()
            .take(MAX_INDEXED_FILES)
        {
            if name_of(&block).starts_with('_')
                || linked.contains(&path_str(&block))
                || block == self.path
                || !self.probe_file(&block)
            {
                continue;
            }
            let target_id = file_id(&block);
            if !self.first(&target_id, "imports", line) {
                continue;
            }
            let mut edge = self.edge(&target_id, "imports", "INFERRED", 0.55, line);
            edge.as_object_mut()
                .unwrap()
                .insert("target_file".into(), json!(path_str(&block)));
            reorder_target_file(&mut edge);
            self.edges.push(edge);
        }
    }

    /// Merge CSS selector nodes and their `contains` edges from this file.
    fn add_selectors(&mut self, (nodes, edges): (Vec<Value>, Vec<Value>)) {
        for node in nodes {
            self.declare(node);
        }
        self.edges.extend(edges);
    }

    /// Selectors of a `{% stylesheet %}` body; `first_line` is where the body
    /// starts.
    fn stylesheet(&mut self, body: &str, first_line: usize) {
        let found = selector_nodes_edges(
            &self.path,
            &self.file_id,
            &css_selectors(body),
            first_line - 1,
        );
        self.add_selectors(found);
    }

    /// Custom-element uses (`<x-y` and `is="x-y"`) in an HTML segment of
    /// rendered output starting at `line`.
    fn html(&mut self, text: &str, line: usize) {
        if !self.want_html || !text.contains('-') {
            return;
        }
        let (mut last, mut current) = (0, line);
        let mut pos = 0;
        while pos <= text.len() {
            super::base::checkpoint();
            let Some(m) = CE_USE.captures_at(text, pos) else {
                break;
            };
            let whole = m.get(0).unwrap();
            let ok = if let Some(tag) = m.get(1) {
                !text[tag.end()..]
                    .chars()
                    .next()
                    .is_some_and(|c| is_word(c) || c == '.' || c == '-')
            } else {
                !text[..whole.start()]
                    .chars()
                    .next_back()
                    .is_some_and(|c| is_word(c) || c == '-')
            };
            if !ok {
                pos = next_char(text, whole.start());
                continue;
            }
            pos = whole.end();
            current += count_nl(text, last, whole.start());
            last = whole.start();
            let name = first_group(&m, &[1, 2, 3]).unwrap().as_str();
            self.custom_element_edge(name, current);
        }
    }

    /// `references` edge to the `<name>` node placed at its
    /// `customElements.define`, else an unresolved one. The node also hangs
    /// from the JS file by `contains`, so `affected` on that file reaches its
    /// users.
    fn custom_element_edge(&mut self, name: &str, line: usize) {
        if RESERVED_ELEMENTS.contains(&name) {
            return;
        }
        let defines = self
            .defines
            .get_or_insert_with(|| custom_element_defines(&self.root))
            .clone();
        let Some((js_path, js_line)) = defines.get(name) else {
            self.unresolved(
                "references",
                "custom_element",
                name,
                &format!("<{name}>"),
                line,
                None,
            );
            return;
        };
        let node_id = make_id(["liquid_ce", path_str(&self.root).as_str(), name]);
        if !self.first(&node_id, "references", line) {
            return;
        }
        if !self.node_ids.contains(&node_id) {
            let js_id = file_id(js_path);
            if *js_path != self.path {
                self.declare(json!({
                    "id": js_id, "label": name_of(js_path), "file_type": "code",
                    "source_file": path_str(js_path), "source_location": null,
                }));
            }
            self.declare(json!({
                "id": node_id, "label": format!("<{name}>"), "file_type": "code",
                "source_file": path_str(js_path), "source_location": format!("L{js_line}"),
            }));
            self.edges.push(json!({
                "source": js_id, "target": node_id, "relation": "contains", "confidence": "EXTRACTED",
                "confidence_score": 1.0, "source_file": path_str(js_path),
                "source_location": format!("L{js_line}"), "weight": 1.0,
            }));
        }
        let edge = self.edge(&node_id, "references", "EXTRACTED", 1.0, line);
        self.edges.push(edge);
    }

    /// INFERRED `references` from each `class` token to every theme selector
    /// of that name. `view` is the file with Liquid and inactive regions
    /// blanked (newlines kept), so a `"` inside `{% if x != "" %}` does not
    /// end the attribute early. A token with no selector in the theme gets
    /// no edge.
    fn classes(&mut self, view: &str) {
        if !view.contains("class") {
            return;
        }
        let index = css_class_index(&self.root);
        if index.is_empty() {
            return;
        }
        let (mut last, mut current) = (0, 1);
        let mut pos = 0;
        while pos <= view.len() {
            super::base::checkpoint();
            let Some(am) = CLASS_ATTR.captures_at(view, pos) else {
                break;
            };
            let whole = am.get(0).unwrap();
            if view[..whole.start()]
                .chars()
                .next_back()
                .is_some_and(|c| is_word(c) || c == '-')
            {
                pos = next_char(view, whole.start());
                continue;
            }
            pos = whole.end();
            let value = first_group(&am, &[1, 2]).unwrap();
            for (offset, token) in py_tokens(value.as_str()) {
                let Some(targets) = CLASS_NAME
                    .is_match(token)
                    .then(|| index.get(token))
                    .flatten()
                    .filter(|t| !t.is_empty())
                else {
                    continue;
                };
                let offset = value.start() + offset;
                current += count_nl(view, last, offset);
                last = offset;
                for (node_id, selector_file, selector_line) in targets {
                    if !self.first(node_id, "references", current) {
                        continue;
                    }
                    self.declare(json!({
                        "id": node_id, "label": format!(".{token}"), "file_type": "code",
                        "source_file": path_str(selector_file),
                        "source_location": format!("L{selector_line}"),
                    }));
                    let edge = self.edge(node_id, "references", "INFERRED", 0.55, current);
                    self.edges.push(edge);
                }
            }
        }
    }

    /// Whether `target` is an existing file inside the theme root: the
    /// containment is checked first, so nothing outside is probed (upstream
    /// probes first and checks after).
    pub(crate) fn probe_file(&self, target: &Path) -> bool {
        inside(&self.root, target) && inputs::is_file(target)
    }

    pub(crate) fn declare(&mut self, node: Value) {
        if let Some(id) = node["id"].as_str()
            && self.node_ids.insert(id.to_string())
        {
            self.nodes.push(node);
        }
    }

    /// `file_edge`: edge to an existing file inside the theme, else an
    /// unresolved reference. Non-Liquid targets get a declared file node so
    /// the edge never dangles.
    pub(crate) fn file_edge(
        &mut self,
        relation: &str,
        kind: &str,
        name: &str,
        target: &Path,
        line: usize,
    ) {
        let state = match self.probe.get(target) {
            Some(state) => *state,
            None => {
                let state = if !inside(&self.root, target) {
                    "out"
                } else if inputs::is_file(target) {
                    "file"
                } else {
                    "missing"
                };
                self.probe.insert(target.to_path_buf(), state);
                state
            }
        };
        if state == "out" {
            return;
        }
        if state == "missing" {
            let label = theme_relative(&self.root, target);
            self.unresolved(relation, kind, name, &label, line, None);
            return;
        }
        let target_id = file_id(target);
        if !self.first(&target_id, relation, line) {
            return;
        }
        if target.extension().is_none_or(|e| e != "liquid") {
            self.declare(json!({
                "id": target_id, "label": name_of(target), "file_type": "code",
                "source_file": path_str(target), "source_location": null,
            }));
        }
        let mut edge = self.edge(&target_id, relation, "EXTRACTED", 1.0, line);
        edge.as_object_mut()
            .unwrap()
            .insert("target_file".into(), json!(path_str(target)));
        reorder_target_file(&mut edge);
        self.edges.push(edge);
    }

    /// Usage node `metafields.<ns>.<key>` linked to its definition(s) in
    /// `.shopify/metafields.json`: EXTRACTED when `var` names the owner type
    /// that defines it, INFERRED to every definition of `(ns, key)`
    /// otherwise; no definition leaves an unresolved node with a `warning`.
    fn metafield_edge(&mut self, var: &str, ns: &str, key: &str, line: usize) {
        let root = self.root.clone();
        let defs = self
            .metafields
            .get_or_insert_with(|| metafield_defs(&root))
            .clone();
        let label = format!("metafields.{ns}.{key}");
        let name = format!("{ns}.{key}");
        let Some(defs) = defs else {
            self.unresolved(
                "references",
                "metafield",
                &name,
                &label,
                line,
                Some("no .shopify/metafields.json"),
            );
            return;
        };
        let exact = METAFIELD_OWNERS
            .contains(&var)
            .then(|| (var.to_string(), ns.to_string(), key.to_string()))
            .filter(|k| defs.contains_key(k));
        let found: Vec<(String, String, String)> = match &exact {
            Some(k) => vec![k.clone()],
            None => defs
                .keys()
                .filter(|k| k.1 == ns && k.2 == key)
                .cloned()
                .collect(),
        };
        if found.is_empty() {
            self.unresolved(
                "references",
                "metafield",
                &name,
                &label,
                line,
                Some("not defined in .shopify/metafields.json"),
            );
            return;
        }
        let use_id = make_id(["liquid_metafield", path_str(&root).as_str(), ns, key]);
        if self.first(&use_id, "references", line) {
            self.declare(json!({
                "id": use_id, "label": label, "file_type": "concept",
                "source_file": path_str(&self.path), "source_location": format!("L{line}"),
            }));
            let edge = self.edge(&use_id, "references", "EXTRACTED", 1.0, line);
            self.edges.push(edge);
        }
        for definition in found {
            let info = &defs[&definition];
            let def_id = make_id([
                "liquid_metafield_def",
                path_str(&root).as_str(),
                definition.0.as_str(),
                definition.1.as_str(),
                definition.2.as_str(),
            ]);
            self.declare(json!({
                "id": def_id, "label": format!("{label}@{}", definition.0), "file_type": "concept",
                "source_file": path_str(&root.join(".shopify").join("metafields.json")),
                "source_location": format!("L{}", info.line),
                "owner": definition.0, "metafield_type": info.kind, "name": info.name,
            }));
            if self.first(&format!("{use_id}>{def_id}"), "references", line) {
                let (confidence, score) = if exact.is_some() {
                    ("EXTRACTED", 1.0)
                } else {
                    ("INFERRED", 0.55)
                };
                self.edges.push(json!({
                    "source": use_id, "target": def_id, "relation": "references",
                    "confidence": confidence, "confidence_score": score,
                    "source_file": path_str(&self.path), "source_location": format!("L{line}"),
                    "weight": 1.0,
                }));
            }
        }
    }

    /// AMBIGUOUS edge to a declared `unresolved` node for a missing target.
    fn unresolved(
        &mut self,
        relation: &str,
        kind: &str,
        name: &str,
        label: &str,
        line: usize,
        warning: Option<&str>,
    ) {
        let target_id = make_id(["ref", "liquid", kind, name]);
        if !self.first(&target_id, relation, line) {
            return;
        }
        let mut node = json!({
            "id": target_id, "label": label, "file_type": "concept",
            "source_file": path_str(&self.path), "source_location": format!("L{line}"),
            "unresolved": true, "ref_kind": kind,
        });
        if let Some(warning) = warning {
            node["warning"] = json!(warning);
        }
        self.declare(node);
        let edge = self.edge(&target_id, relation, "AMBIGUOUS", 0.2, line);
        self.edges.push(edge);
    }

    /// `references` edge to a translation key found in the default locale.
    fn key_edge(&mut self, key: &str, line: usize) {
        if key.starts_with("shopify.") {
            return;
        }
        let root = self.root.clone();
        let Some((locale_path, data)) = self
            .locale
            .get_or_insert_with(|| default_locale(&root, ".default.json"))
            .clone()
        else {
            return;
        };
        if !has_key(&data, key) {
            self.unresolved("references", "t", key, key, line, None);
            return;
        }
        let target_id = make_id(["liquid_t", key]);
        if !self.first(&target_id, "references", line) {
            return;
        }
        self.declare(json!({
            "id": target_id, "label": key, "file_type": "concept",
            "source_file": path_str(&locale_path), "source_location": null,
        }));
        let edge = self.edge(&target_id, "references", "EXTRACTED", 1.0, line);
        self.edges.push(edge);
    }

    /// `references` edge to a `t:` key found in the default `*.schema.json`
    /// locale.
    fn schema_key_edge(&mut self, key: &str, line: usize) {
        let root = self.root.clone();
        let Some((locale_path, data)) = self
            .schema_locale
            .get_or_insert_with(|| default_locale(&root, ".default.schema.json"))
            .clone()
        else {
            return;
        };
        if !has_key(&data, key) {
            self.unresolved(
                "references",
                "schema_t",
                key,
                &format!("t:{key}"),
                line,
                None,
            );
            return;
        }
        let target_id = make_id(["liquid_t_schema", key]);
        if !self.first(&target_id, "references", line) {
            return;
        }
        self.declare(json!({
            "id": target_id, "label": format!("t:{key}"), "file_type": "concept",
            "source_file": path_str(&locale_path), "source_location": null,
        }));
        let edge = self.edge(&target_id, "references", "EXTRACTED", 1.0, line);
        self.edges.push(edge);
    }

    /// Link every `t:<key>` string inside a parsed schema to the schema
    /// locale; each quoted occurrence in `text` gets its own line.
    pub(crate) fn schema_keys(&mut self, data: &Value, text: &str, first_line: usize) {
        let mut keys = BTreeSet::new();
        let mut stack = vec![data];
        while let Some(node) = stack.pop() {
            match node {
                Value::Object(map) => stack.extend(map.values()),
                Value::Array(items) => stack.extend(items),
                Value::String(s) if s.starts_with("t:") && s.chars().count() > 2 => {
                    keys.insert(s[2..].to_string());
                }
                _ => {}
            }
        }
        // Every occurrence of each key's JSON string in `text` (upstream finds
        // them with a search per key, which is quadratic in the number of
        // keys), in time linear in `text` ([`json_string_hits`]).
        let needles: Vec<String> = keys
            .iter()
            .map(|key| serde_json::to_string(&format!("t:{key}")).unwrap_or_default())
            .collect();
        let keyed: Vec<&String> = keys.iter().collect();
        let mut hits: HashMap<&String, Vec<usize>> = HashMap::new();
        for (at, needle) in json_string_hits(text, &needles) {
            hits.entry(keyed[needle]).or_default().push(at);
        }
        let lines = LineIndex::new(text);
        for key in &keys {
            match hits.get(key) {
                None => self.schema_key_edge(key, first_line),
                Some(found) => {
                    for &at in found {
                        self.schema_key_edge(key, first_line + lines.before(at));
                    }
                }
            }
        }
    }

    fn first(&mut self, target_id: &str, relation: &str, line: usize) -> bool {
        self.seen
            .insert((target_id.to_string(), relation.to_string(), line))
    }

    /// `references` edge to a global setting of `config/settings_schema.json`
    /// (or an unresolved one).
    fn setting_edge(&mut self, sid: &str, line: usize) {
        let root = self.root.clone();
        let ids = self
            .settings
            .get_or_insert_with(|| settings_schema(&root))
            .clone();
        let label = format!("settings.{sid}");
        let Some(at) = ids
            .as_ref()
            .and_then(|ids| ids.iter().find(|(id, _)| id == sid).map(|(_, at)| *at))
        else {
            self.unresolved("references", "setting", &label, &label, line, None);
            return;
        };
        let node = setting_node(&root, sid, at);
        let id = node["id"].as_str().unwrap_or("").to_string();
        if !self.first(&id, "references", line) {
            return;
        }
        self.declare(node);
        let edge = self.edge(&id, "references", "EXTRACTED", 1.0, line);
        self.edges.push(edge);
    }

    /// Edge to the `<scope>.settings.<sid>` declared at line `at` of the
    /// `{% schema %}` of `file`.
    #[allow(clippy::too_many_arguments)]
    fn schema_setting_edge(
        &mut self,
        scope: &str,
        file: &Path,
        parts: &[String],
        sid: &str,
        at: usize,
        line: usize,
        inferred: bool,
    ) {
        let label = format!("{scope}.settings.{sid}");
        let file_str = path_str(file);
        let mut id_parts: Vec<&str> = vec!["liquid_schema_setting", file_str.as_str()];
        id_parts.extend(parts.iter().map(String::as_str));
        id_parts.push(sid);
        let target_id = make_id(id_parts);
        if !self.first(&target_id, "references", line) {
            return;
        }
        self.declare(json!({
            "id": target_id, "label": label, "file_type": "concept",
            "source_file": file_str, "source_location": format!("L{at}"),
        }));
        let (confidence, score) = if inferred {
            ("INFERRED", 0.55)
        } else {
            ("EXTRACTED", 1.0)
        };
        let edge = self.edge(&target_id, "references", confidence, score, line);
        self.edges.push(edge);
    }

    /// Resolve the pending `section.settings.x` / `block.settings.x` once the
    /// file's schema is known. A section reads its own `settings` and the
    /// `blocks[].settings` of its blocks; a theme block reads its own and
    /// those of the sections that place it statically; a snippet those of
    /// the files that render it. Anything else is AMBIGUOUS.
    fn resolve_settings(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let area = self
            .path
            .strip_prefix(&self.root)
            .ok()
            .and_then(|rel| rel.components().next())
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut index: Option<Arc<ThemeIndex>> = None;
        let mut parents: Vec<Arc<FileInfo>> = vec![];
        let mut callers: Vec<String> = vec![];
        for (scope, sid, line) in std::mem::take(&mut self.pending) {
            if index.is_none() && (area == "snippets" || (scope == "section" && area == "blocks")) {
                let built = theme_index(&self.root);
                let stem = stem_of(&self.path);
                parents = built.parents_of_block(&stem);
                callers = if area == "snippets" {
                    built.callers_closure(&format!("snippets/{stem}.liquid"))
                } else {
                    vec![]
                };
                index = Some(built);
            }
            let label = format!("{scope}.settings.{sid}");
            let own = |kind: &str| -> Vec<Hit> {
                self.own_settings
                    .get(&sid)
                    .map(|at| vec![(self.path.clone(), vec![kind.to_string()], *at)])
                    .unwrap_or_default()
            };
            let (hits, inferred) = match (scope.as_str(), area.as_str()) {
                ("section", "sections") => (own("section"), false),
                ("block", "blocks") => (own("block"), false),
                ("block", "sections") => {
                    let hits: Vec<Hit> = self
                        .block_settings
                        .iter()
                        .enumerate()
                        .filter_map(|(i, d)| {
                            d.get(&sid).map(|at| {
                                (self.path.clone(), vec!["block".into(), i.to_string()], *at)
                            })
                        })
                        .collect();
                    let inferred = hits.len() > 1;
                    (hits, inferred)
                }
                ("section", "blocks") => {
                    let hits: Vec<Hit> = parents
                        .iter()
                        .filter_map(|s| {
                            s.own
                                .get(&sid)
                                .map(|at| (s.path.clone(), vec!["section".into()], *at))
                        })
                        .collect();
                    let inferred = parents.len() > 1 || hits.len() > 1;
                    (hits, inferred)
                }
                (_, "snippets") if index.is_some() => (
                    snippet_hits(index.as_ref().unwrap(), &callers, &scope, &sid),
                    true,
                ),
                _ => (vec![], false),
            };
            if hits.is_empty() {
                self.unresolved("references", "setting", &label, &label, line, None);
                continue;
            }
            for (file, parts, at) in hits {
                self.schema_setting_edge(&scope, &file, &parts, &sid, at, line, inferred);
            }
        }
    }

    /// Handle one tag body or one line of a `{% liquid %}` block.
    fn statement(&mut self, text: &str, line: usize) {
        // Markup echoed from a tag or an output, e.g. `echo '<x-y>'`.
        self.html(text, line);
        let lines = (text.contains("metafields") || text.contains("settings"))
            .then(|| LineIndex::new(text));
        if text.contains("metafields") {
            let lines = lines.as_ref().unwrap();
            for m in METAFIELD_USE.captures_iter(text) {
                let at = line + lines.before(m.get(0).unwrap().start());
                if m.get(2).is_some() {
                    self.metafield_edge(&m[1], &m[2], &m[3], at);
                } else {
                    let var = m.get(4).map_or("", |v| v.as_str());
                    self.metafield_edge(var, &m[5], &m[6], at);
                }
            }
        }
        if text.contains("settings") {
            let mut pos = 0;
            while pos <= text.len() {
                super::base::checkpoint();
                let Some(m) = SETTING_USE.captures_at(text, pos) else {
                    break;
                };
                let start = m.get(0).unwrap().start();
                let before = &text[..start];
                if before
                    .chars()
                    .next_back()
                    .is_some_and(|c| is_word(c) || c == '.')
                    || before.ends_with("t:")
                {
                    pos = next_char(text, start);
                    continue;
                }
                pos = m.get(0).unwrap().end();
                let scope = &m[1];
                let sid = first_group(&m, &[2, 3, 4]).unwrap().as_str();
                // A tag body can span lines.
                let at = line + lines.as_ref().map_or(0, |l| l.before(start));
                if scope == "settings" {
                    self.setting_edge(sid, at);
                } else {
                    let scope = scope.split('.').next().unwrap_or("").to_string();
                    self.pending.push((scope, sid.to_string(), at));
                }
            }
        }
        let mut pos = 0;
        while pos <= text.len() {
            super::base::checkpoint();
            let Some(m) = FILTER.captures_at(text, pos) else {
                break;
            };
            let whole = m.get(0).unwrap();
            if !FILTERS.contains(&&m[3]) {
                pos = next_char(text, whole.start());
                continue;
            }
            pos = whole.end();
            let name = first_group(&m, &[1, 2]).unwrap().as_str();
            if ASSET_FILTERS.contains(&&m[3]) {
                self.asset(name, line);
            } else {
                self.key_edge(name, line);
            }
        }
        let Some(head) = STMT_NAME.captures(text) else {
            return;
        };
        let tag = head.get(1).unwrap().as_str();
        let rest = &text[head.get(0).unwrap().end()..];
        let arg = NAME_ARG.captures(rest);
        let arg_name = arg
            .as_ref()
            .and_then(|a| first_group(a, &[1, 2]))
            .map(|m| m.as_str());
        match tag {
            "render" | "include" | "section" => {
                if let Some(name) = arg_name.filter(|n| safe_component(n)) {
                    let (folder, kind) = if tag == "section" {
                        ("sections", "section")
                    } else {
                        ("snippets", "snippet")
                    };
                    let target = self.root.join(folder).join(format!("{name}.liquid"));
                    self.file_edge("imports", kind, name, &target, line);
                }
            }
            "sections" => {
                if let Some(name) = arg_name.filter(|n| safe_component(n)) {
                    let target = self.root.join("sections").join(format!("{name}.json"));
                    self.file_edge("imports", "section_group", name, &target, line);
                }
            }
            "content_for" => {
                if arg_name == Some("blocks") && self.blocks_line.is_none() {
                    self.blocks_line = Some(line);
                }
                if arg_name == Some("block") {
                    let after = &rest[arg.as_ref().unwrap().get(0).unwrap().end()..];
                    if let Some(m) = BLOCK_TYPE.captures(after)
                        && let Some(block) = first_group(&m, &[1, 2]).map(|m| m.as_str())
                        && safe_component(block)
                    {
                        self.static_blocks.insert(block.to_string());
                        let target = self.root.join("blocks").join(format!("{block}.liquid"));
                        self.file_edge("imports", "block", block, &target, line);
                    }
                }
            }
            _ => {}
        }
    }

    fn asset(&mut self, name: &str, line: usize) {
        // Old font stacks write 'x.eot?#iefix' | asset_url: the file is the
        // part before ? or #.
        let name = name.split(['?', '#']).next().unwrap_or("");
        if !safe_asset(name) {
            return;
        }
        let direct = self.root.join("assets").join(name);
        let liquid = self.root.join("assets").join(format!("{name}.liquid"));
        let target = if self.probe_file(&direct) {
            direct
        } else if self.probe_file(&liquid) {
            liquid
        } else {
            direct
        };
        self.file_edge("references", "asset", name, &target, line);
    }

    /// `references` for `enabled_on` / `disabled_on` templates and section
    /// groups.
    fn availability(&mut self, data: &Map<String, Value>, text: &SchemaText<'_>, line: usize) {
        let body = text.body;
        for key in ["enabled_on", "disabled_on"] {
            let Some(Value::Object(spec)) = data.get(key) else {
                continue;
            };
            let key_at = body.find(&format!("\"{key}\"")).unwrap_or(0);
            let quoted = text.quoted_from(key_at);
            for (field, kind) in [("templates", "template"), ("groups", "section_group")] {
                let Some(Value::Array(names)) = spec.get(field) else {
                    continue;
                };
                for name in names {
                    let Some(name) = name.as_str() else {
                        continue;
                    };
                    if name == "*"
                        || name.is_empty()
                        || name.starts_with('/')
                        || name.contains('\\')
                        || name.contains("..")
                        || name.contains('\0')
                    {
                        continue;
                    }
                    let candidates = if kind == "template" {
                        [
                            self.root.join("templates").join(format!("{name}.json")),
                            self.root.join("templates").join(format!("{name}.liquid")),
                        ]
                    } else {
                        [
                            self.root
                                .join("sections")
                                .join(format!("{name}-group.json")),
                            self.root.join("sections").join(format!("{name}.json")),
                        ]
                    };
                    let target = candidates
                        .iter()
                        .find(|c| self.probe_file(c))
                        .unwrap_or(&candidates[0])
                        .clone();
                    let needle = format!("\"{name}\"");
                    let entry_line = quoted
                        .get(needle.as_str())
                        .map_or(line, |&at| line + text.lines.before(at));
                    self.file_edge("references", kind, name, &target, entry_line);
                }
            }
        }
    }

    /// The line of the first `"type": "<block_type>"` at or after `start`.
    fn type_line(text: &SchemaText<'_>, start: usize, block_type: &str, line: usize) -> usize {
        text.types
            .get(block_type)
            .and_then(|at| at.get(at.partition_point(|&p| p < start)))
            .map_or(line, |&p| line + text.lines.before(p))
    }

    /// `imports` for each `presets[].blocks` type (nested too) that has a
    /// `blocks/` file.
    fn preset_blocks(&mut self, data: &Map<String, Value>, text: &SchemaText<'_>, line: usize) {
        let Some(Value::Array(presets)) = data.get("presets") else {
            return;
        };
        let start = text.body.find("\"presets\"").unwrap_or(0);
        let mut seen = HashSet::new();
        let mut stack: Vec<(&Value, usize)> = presets.iter().rev().map(|p| (p, 0)).collect();
        while let Some((node, depth)) = stack.pop() {
            let Some(map) = node.as_object().filter(|_| depth <= 32) else {
                continue;
            };
            let children: Vec<&Value> = match map.get("blocks") {
                Some(Value::Object(children)) => children.values().collect(),
                Some(Value::Array(children)) => children.iter().collect(),
                _ => vec![],
            };
            stack.extend(children.into_iter().rev().map(|c| (c, depth + 1)));
            if depth == 0 {
                continue;
            }
            let Some(block_type) = map.get("type").and_then(Value::as_str) else {
                continue;
            };
            if block_type.starts_with('@')
                || block_type.starts_with("shopify://")
                || !seen.insert(block_type)
            {
                continue;
            }
            if !safe_component(block_type) {
                continue;
            }
            let target = self
                .root
                .join("blocks")
                .join(format!("{block_type}.liquid"));
            if !self.probe_file(&target) {
                continue;
            }
            let entry_line = Self::type_line(text, start, block_type, line);
            self.file_edge("imports", "block", block_type, &target, entry_line);
        }
    }

    /// `blocks[]` entries of a section/block schema that name a theme block
    /// file, and everything else a schema links.
    fn schema(&mut self, body: &str, line: usize) {
        let Ok(data) = serde_json::from_str::<Value>(body) else {
            return;
        };
        self.schema_keys(&data, body, line);
        let Value::Object(data) = data else {
            return;
        };
        (self.own_settings, self.block_settings) = schema_setting_ids(&data, body, line);
        let text = SchemaText::new(body);
        self.preset_blocks(&data, &text, line);
        self.availability(&data, &text, line);
        let Some(Value::Array(blocks)) = data.get("blocks") else {
            return;
        };
        if blocks
            .iter()
            .any(|b| b.get("type").and_then(Value::as_str) == Some("@theme"))
        {
            self.accepts_theme = true;
        }
        let search_from = body.find("\"blocks\"");
        for entry in blocks {
            let Some(map) = entry.as_object() else {
                continue;
            };
            let Some(block_type) = map.get("type").and_then(Value::as_str) else {
                continue;
            };
            if map.contains_key("name")
                || block_type.starts_with('@')
                || !safe_component(block_type)
            {
                continue;
            }
            self.static_blocks.insert(block_type.to_string());
            let entry_line =
                search_from.map_or(line, |from| Self::type_line(&text, from, block_type, line));
            let target = self
                .root
                .join("blocks")
                .join(format!("{block_type}.liquid"));
            self.file_edge("imports", "block", block_type, &target, entry_line);
        }
    }
}

static TYPE_PROP: LazyLock<Regex> = LazyLock::new(|| compile(r#"^"type"\s*:\s*"([^"\\]*)""#));

/// A schema body with what its line lookups need, built once per schema
/// (each lookup searched the body from its start, quadratic in the number
/// of entries).
struct SchemaText<'b> {
    body: &'b str,
    lines: LineIndex,
    /// Block type -> offsets of its `"type": "<name>"`, in order.
    types: HashMap<&'b str, Vec<usize>>,
}
impl<'b> SchemaText<'b> {
    fn new(body: &'b str) -> Self {
        let mut types: HashMap<&'b str, Vec<usize>> = HashMap::new();
        for (at, _) in body.match_indices("\"type\"") {
            if let Some(m) = TYPE_PROP.captures(&body[at..]) {
                types
                    .entry(m.get(1).unwrap().as_str())
                    .or_default()
                    .push(at);
            }
        }
        Self {
            body,
            lines: LineIndex::new(body),
            types,
        }
    }
    /// The first offset at or after `from` of every quoted text `"..."`
    /// (from one `"` to the next), so a `"<name>"` needle is found in one
    /// lookup.
    fn quoted_from(&self, from: usize) -> HashMap<&'b str, usize> {
        let mut out = HashMap::new();
        let quotes: Vec<usize> = self.body[from..]
            .match_indices('"')
            .map(|(i, _)| i + from)
            .collect();
        for pair in quotes.windows(2) {
            out.entry(&self.body[pair[0]..=pair[1]]).or_insert(pair[0]);
        }
        out
    }
}

/// Upstream builds the edge with `target_file` right after `target`; keep
/// that key order.
fn reorder_target_file(edge: &mut Value) {
    let Some(map) = edge.as_object_mut() else {
        return;
    };
    let Some(target_file) = map.shift_remove("target_file") else {
        return;
    };
    let mut out = Map::new();
    for (k, v) in std::mem::take(map) {
        let after_target = k == "target";
        out.insert(k, v);
        if after_target {
            out.insert("target_file".into(), target_file.clone());
        }
    }
    *map = out;
}

/// Whitespace-separated tokens of `text` (Python's `\S+`), as `(offset,
/// token)`.
fn py_tokens(text: &str) -> Vec<(usize, &str)> {
    let space = |c: char| matches!(c, '\t' | '\n' | '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1f' | ' ' | '\u{85}' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}');
    let mut out = vec![];
    let mut start = None;
    for (i, c) in text.char_indices() {
        match (space(c), start) {
            (true, Some(s)) => {
                out.push((s, &text[s..i]));
                start = None;
            }
            (false, None) => start = Some(i),
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push((s, &text[s..]));
    }
    out
}

/// `_theme_sources`: sorted theme files: `assets/` matches of
/// `asset_suffixes` plus, when `liquid`, the Liquid folders.
fn theme_sources(root: &Path, asset_suffixes: &[&str], liquid: bool) -> Vec<PathBuf> {
    let mut files = vec![];
    let assets = root.join("assets");
    if inside(root, &assets) && inputs::is_dir(&assets) {
        for suffix in asset_suffixes {
            // Capped like the Liquid folders (upstream lists every asset).
            files.extend(
                glob_suffix(root, &assets, suffix)
                    .into_iter()
                    .take(MAX_INDEXED_FILES),
            );
        }
    }
    if liquid {
        for area in THEME_LIQUID_DIRS {
            let folder = root.join(area);
            if inside(root, &folder) && inputs::is_dir(&folder) {
                files.extend(
                    glob_suffix(root, &folder, ".liquid")
                        .into_iter()
                        .take(MAX_INDEXED_FILES),
                );
            }
        }
    }
    // A link to a file outside the theme is neither probed nor read.
    files.retain(|f| inside(root, f) && inputs::is_file(f));
    files
}

/// `_blank_js_comments`: blank `//` and `/* */` comments, keeping offsets and
/// newlines; strings and template literals are untouched.
fn blank_js_comments(text: &str) -> String {
    JS_NOISE
        .replace_all(text, |c: &regex::Captures<'_>| {
            super::base::checkpoint();
            let chunk = &c[0];
            if chunk.starts_with(['"', '\'', '`']) {
                chunk.to_string()
            } else {
                blank(chunk)
            }
        })
        .into_owned()
}

/// `_blank_spans`: `text` with JS comments blanked inside each `(begin,
/// stop)` span only (Python slicing: an overlapping span repeats text).
fn blank_spans(text: &str, spans: &[(usize, usize)]) -> String {
    let mut out = String::new();
    let mut pos = 0;
    for &(begin, stop) in spans {
        out.push_str(py_slice(text, pos, begin));
        out.push_str(&blank_js_comments(py_slice(text, begin, stop)));
        pos = stop;
    }
    out.push_str(py_slice(text, pos, text.len()));
    out
}

type Defines = BTreeMap<String, (PathBuf, usize)>;
static CE_CACHE: LazyLock<RootCache<Defines>> = LazyLock::new(Mutex::default);

/// `_custom_element_defines`: `{name: (file, line)}` of every
/// `customElements.define('x-y', …)` in the theme's JS (`assets/*.js`,
/// `assets/*.js.liquid` and `{% javascript %}` bodies); the first in sorted
/// order wins. Cached per root until a scanned file is added or touched.
fn custom_element_defines(root: &Path) -> Arc<Defines> {
    let files = theme_sources(root, &[".js", ".js.liquid"], true);
    let sig = signature(&files);
    if let Some((at, found)) = CE_CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(root)
        && *at == sig
    {
        return found.clone();
    }
    let mut found = Defines::new();
    for f in &files {
        let Some(text) = read_text(root, f) else {
            continue;
        };
        if !text.contains("customElements") {
            continue;
        }
        let in_assets = f
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|n| n == "assets");
        let (text, spans) = if f.extension().is_some_and(|e| e == "liquid") && !in_assets {
            let mut spans: Vec<(usize, usize)> = vec![];
            let mut ends = EndTags::new(&text);
            for opener in JAVASCRIPT_OPEN.find_iter(&text) {
                // An opener inside the previous body (a second opener before
                // its closer, or after an unclosed one) adds no span: upstream
                // slices the text again from there, which shifts the offsets
                // and, with many unclosed openers, copies the rest of the
                // file once per opener.
                if spans.last().is_some_and(|&(_, stop)| opener.start() < stop) {
                    continue;
                }
                let end = ends.find(opener.end(), "endjavascript");
                spans.push((opener.end(), end.map_or(text.len(), |e| e.0)));
            }
            (blank_spans(&text, &spans), spans)
        } else {
            let blanked = blank_js_comments(&text);
            let len = blanked.len();
            (blanked, vec![(0, len)])
        };
        let lines = LineIndex::new(&text);
        for (begin, stop) in spans {
            // Overlapping spans (a second opener before the first closer)
            // shift the text, as upstream's slicing does; an offset that no
            // longer falls on a character boundary finds nothing.
            let (begin, stop) = (begin.min(text.len()), stop.min(text.len()));
            if begin >= stop || !text.is_char_boundary(begin) || !text.is_char_boundary(stop) {
                continue;
            }
            for m in CE_DEFINE.captures_iter(&text[begin..stop]) {
                let start = begin + m.get(0).unwrap().start();
                let name = first_group(&m, &[1, 2]).unwrap().as_str().to_string();
                let line = lines.before(start) + 1;
                found.entry(name).or_insert((f.clone(), line));
            }
        }
    }
    let found = Arc::new(found);
    CE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(root.to_path_buf(), (sig, found.clone()));
    found
}

type ClassIndex = BTreeMap<String, Vec<(String, PathBuf, usize)>>;
static CSS_CACHE: LazyLock<RootCache<ClassIndex>> = LazyLock::new(Mutex::default);

/// `_css_class_index`: `{class name: [(selector node id, file, line)]}` for
/// every `.name` selector the theme defines, from `assets/*.css`,
/// `assets/*.css.liquid` (Liquid stripped) and `{% stylesheet %}` bodies.
/// Ids come from [`css_selector_id`], so they equal the nodes the CSS
/// extraction creates.
fn css_class_index(root: &Path) -> Arc<ClassIndex> {
    let files = theme_sources(root, &[".css", ".css.liquid"], true);
    let sig = signature(&files);
    if let Some((at, index)) = CSS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(root)
        && *at == sig
    {
        return index.clone();
    }
    let mut index = ClassIndex::new();
    let mut add = |path: &Path, selectors: Vec<(String, usize)>, offset: usize| {
        let mut first: Vec<(String, usize)> = vec![];
        let mut named = HashSet::new();
        for (selector, line) in selectors {
            if let Some(name) = selector.strip_prefix('.')
                && named.insert(name.to_string())
            {
                first.push((name.to_string(), line + offset));
            }
        }
        for (name, line) in first {
            let id = css_selector_id(&path_str(path), &format!(".{name}"));
            index
                .entry(name)
                .or_default()
                .push((id, path.to_path_buf(), line));
        }
    };
    for f in &files {
        let Some(text) = read_text(root, f) else {
            continue;
        };
        if f.parent()
            .and_then(Path::file_name)
            .is_some_and(|n| n == "assets")
        {
            let css = if name_of(f).ends_with(".liquid") {
                strip_liquid(&text, "", false)
            } else {
                text
            };
            add(f, css_selectors(&css), 0);
            continue;
        }
        if !text.contains("stylesheet") {
            continue;
        }
        let lines = LineIndex::new(&text);
        let mut ends = EndTags::new(&text);
        let mut covered = 0;
        for opener in STYLESHEET_OPEN.find_iter(&text) {
            // An opener inside the previous body adds nothing new: its
            // selectors were indexed with that body (upstream scans the rest
            // again, once per opener).
            if opener.start() < covered {
                continue;
            }
            let end = ends.find(opener.end(), "endstylesheet");
            let stop = end.map_or(text.len(), |e| e.0);
            covered = stop;
            let body = py_slice(&text, opener.end(), stop);
            add(f, css_selectors(body), lines.before(opener.end()));
        }
    }
    let index = Arc::new(index);
    CSS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(root.to_path_buf(), (sig, index.clone()));
    index
}

/// The tag or output opened at or after `i`, as upstream's tokenizer finds
/// it: `(is_tag, start, close)`, with `close` `None` when no closer of its
/// kind is left (the opener is then plain text).
struct Tokens<'s> {
    src: &'s str,
    next_t: Option<Option<usize>>,
    next_o: Option<Option<usize>>,
    tag_close: Option<Option<usize>>,
    out_close: Option<Option<usize>>,
}

impl<'s> Tokens<'s> {
    fn new(src: &'s str) -> Self {
        Self {
            src,
            next_t: None,
            next_o: None,
            tag_close: None,
            out_close: None,
        }
    }
    fn find(&self, needle: &str, from: usize) -> Option<usize> {
        self.src.get(from..)?.find(needle).map(|p| p + from)
    }
    /// The next opener at or after `i`: `None` when none is left; otherwise
    /// `(is_tag, start, close)`, `close` `None` when no closer is left.
    fn next(&mut self, i: usize) -> Option<(bool, usize, Option<usize>, bool)> {
        // A cached offset below `i` is stale; `Some(None)` = none left.
        if self.next_t.is_none_or(|t| t.is_some_and(|t| t < i)) {
            self.next_t = Some(self.find("{%", i));
        }
        if self.next_o.is_none_or(|o| o.is_some_and(|o| o < i)) {
            self.next_o = Some(self.find("{{", i));
        }
        let (t, o) = (self.next_t.flatten(), self.next_o.flatten());
        if t.is_none() && o.is_none() {
            return None;
        }
        let is_tag = t.is_some() && (o.is_none() || t < o);
        let start = if is_tag { t.unwrap() } else { o.unwrap() };
        let (cache, needle) = if is_tag {
            (&mut self.tag_close, "%}")
        } else {
            (&mut self.out_close, "}}")
        };
        if cache.is_none_or(|c| c.is_some_and(|c| c < start + 2)) {
            *cache = Some(
                self.src
                    .get(start + 2..)
                    .and_then(|s| s.find(needle))
                    .map(|p| p + start + 2),
            );
        }
        let close = cache.flatten();
        Some((is_tag, start, close, o.is_none()))
    }
}

/// `_scan`: walk `{% %}` / `{{ }}` tokens in order, honouring masked
/// regions.
fn scan(src: &str, out: &mut Collector) {
    let mut ends = EndTags::new(src);
    let mut line_starts = vec![0];
    line_starts.extend(src.match_indices('\n').map(|(i, _)| i + 1));
    let line_of = |offset: usize| line_starts.partition_point(|&s| s <= offset);
    let n = src.len();
    let bytes = src.as_bytes();
    let mut tokens = Tokens::new(src);
    let mut i = 0;
    let mut comment_depth = 0usize;
    let mut skip_until: Option<&str> = None;
    // Start of the HTML text not yet handed to `out.html`.
    let mut seg = 0;
    while i < n {
        let Some((is_tag, start, close, no_output)) = tokens.next(i) else {
            break;
        };
        let Some(close) = close else {
            // No closer left for this opener kind: it is plain text.
            i = start + 2;
            if is_tag && no_output {
                break;
            }
            continue;
        };
        let mut body_start = start + 2;
        let mut body_end = close;
        if body_start < body_end && bytes[body_start] == b'-' {
            body_start += 1;
        }
        if body_end > body_start && bytes[body_end - 1] == b'-' {
            body_end -= 1;
        }
        let body = &src[body_start..body_end];
        if start > seg && comment_depth == 0 && skip_until.is_none() {
            out.html(&src[seg..start], line_of(seg));
        }
        i = close + 2;
        seg = i;
        if !is_tag {
            if comment_depth == 0 && skip_until.is_none() {
                out.statement(body, line_of(start));
            }
            continue;
        }
        let head = STMT_NAME.captures(body);
        let name = head.as_ref().map_or("", |h| h.get(1).unwrap().as_str());
        if let Some(until) = skip_until {
            if name == until {
                skip_until = None;
            }
            continue;
        }
        if comment_depth > 0 {
            if name == "comment" {
                comment_depth += 1;
            } else if name == "endcomment" {
                comment_depth -= 1;
            }
            continue;
        }
        let stylesheet_end = (name == "stylesheet")
            .then(|| ends.find(i, "endstylesheet"))
            .flatten();
        if name == "comment" {
            comment_depth = 1;
        } else if let Some(end) = stylesheet_end {
            out.stylesheet(&src[i..end.0], line_of(i));
            i = end.1;
            seg = i;
        } else if let Some(until) = skip_until_of(name) {
            skip_until = Some(until);
        } else if name == "schema" {
            if let Some(end) = ends.find(i, "endschema") {
                out.schema(&src[i..end.0], line_of(i));
                i = end.1;
                seg = i;
            }
        } else if name == "liquid" {
            let skip = head.as_ref().map_or(0, |h| h.get(0).unwrap().end());
            liquid_block(body, skip, line_of(body_start), out);
        } else if body.trim_start().starts_with('#') {
            continue;
        } else {
            out.statement(body, line_of(start));
        }
    }
    if seg < n && comment_depth == 0 && skip_until.is_none() {
        out.html(&src[seg..], line_of(seg));
    }
}

fn skip_until_of(name: &str) -> Option<&'static str> {
    match name {
        "raw" => Some("endraw"),
        "doc" => Some("enddoc"),
        "stylesheet" => Some("endstylesheet"),
        "javascript" => Some("endjavascript"),
        _ => None,
    }
}

/// `_find_end_tag`: offsets (start of the closing tag, just after it) of the
/// next `{% name %}`.
fn find_end_tag(src: &str, start: usize, name: &str) -> Option<(usize, usize)> {
    let start = start.min(src.len());
    for m in END_TAG.captures_iter(&src[start..]) {
        if &m[1] != name {
            continue;
        }
        let whole = m.get(0).unwrap();
        let after = start + whole.end();
        let close = src[after..].find("%}")? + after;
        return Some((start + whole.start(), close + 2));
    }
    None
}

/// `_liquid_block`: the lines of a `{% liquid %}` tag as statements.
fn liquid_block(body: &str, skip: usize, body_line: usize, out: &mut Collector) {
    let first_line = body_line + count_nl(body, 0, skip);
    let mut comment_depth = 0usize;
    for (index, raw) in body[skip..].split('\n').enumerate() {
        let line = first_line + index;
        let stmt = raw.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c));
        if stmt.is_empty() || stmt.starts_with('#') {
            continue;
        }
        let word = STMT_NAME
            .captures(stmt)
            .map_or("", |h| h.get(1).unwrap().as_str());
        if comment_depth > 0 {
            if word == "comment" {
                comment_depth += 1;
            } else if word == "endcomment" {
                comment_depth -= 1;
            }
            continue;
        }
        if word == "comment" {
            comment_depth = 1;
            continue;
        }
        out.statement(stmt, line);
    }
}

/// Extract theme-composition edges from a Shopify theme `.liquid` file;
/// only the file node when the file is not inside a theme root.
pub fn extract_liquid(path: &Path) -> Value {
    let Ok(src) = super::base::read_source_text(path, true) else {
        return json!({"error": format!("cannot read {}", path_str(path))});
    };
    let path = crate::detect_ignore::absolute_lexical(path);
    let root = find_theme_root(&path);
    let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut out = Collector::new(&path, root.as_deref().unwrap_or(&parent));
    if root.is_some() {
        let name = name_of(&path);
        scan(&src, &mut out);
        if !name.ends_with(".css.liquid") && !name.ends_with(".js.liquid") {
            out.classes(&strip_liquid(&src, "", true));
        }
        out.inferred_theme_blocks();
        out.resolve_settings();
        if name.ends_with(".css.liquid") {
            let found = selector_nodes_edges(
                &path,
                &out.file_id,
                &css_selectors(&strip_liquid(&src, "", false)),
                0,
            );
            out.add_selectors(found);
        } else if name.ends_with(".js.liquid") {
            add_js_symbols(&path, &src, &mut out);
        }
    }
    json!({"nodes": out.nodes, "edges": out.edges})
}

/// Run the Liquid-stripped source of a `.js.liquid` asset through the JS
/// extractor, in memory. Line numbers match the Liquid file; a JS
/// extraction error leaves the Liquid result untouched.
fn add_js_symbols(path: &Path, src: &str, out: &mut Collector) {
    let stripped = strip_liquid(src, "0", false);
    let result = crate::extract_languages::generic(path, "JS", Some(stripped.as_bytes()));
    if result.get("error").is_some_and(|e| !e.is_null()) {
        return;
    }
    for node in result["nodes"].as_array().into_iter().flatten() {
        out.declare(node.clone());
    }
    out.edges
        .extend(result["edges"].as_array().into_iter().flatten().cloned());
}

/// `_strip_liquid`: `src` with every Liquid tag, output and `comment`/`doc`
/// body replaced by spaces, newlines kept. Tokenizes like [`scan`] (nested
/// `comment`, an opener without closer is text); `raw` bodies stay, since
/// Liquid emits them verbatim. `output_fill`, one ASCII character, replaces
/// the first character of each `{{ }}` (`"0"` keeps JS expressions
/// parseable; any other fill is not used); `drop_schema`
/// blanks `{% schema %}` bodies too (JSON, never rendered).
pub fn strip_liquid(src: &str, output_fill: &str, drop_schema: bool) -> String {
    let n = src.len();
    let mut pieces = String::with_capacity(n);
    // Start of the text not yet emitted.
    let mut pos = 0;
    let mut i = 0;
    // Open {% comment %} blocks.
    let mut depth = 0i64;
    let mut tokens = Tokens::new(src);
    let mut ends = EndTags::new(src);
    // Only an ASCII fill keeps the byte length (each `{{` is two ASCII
    // bytes); any other is not used.
    let output_fill = output_fill
        .get(..1)
        .filter(|f| f.is_ascii() && output_fill.len() == 1)
        .unwrap_or("");
    let emit = |pieces: &mut String, pos: &mut usize, upto: usize, keep: bool| {
        let chunk = &src[*pos..upto.max(*pos)];
        if keep {
            pieces.push_str(chunk);
        } else {
            pieces.push_str(&blank(chunk));
        }
        *pos = upto.max(*pos);
    };
    while i < n {
        let Some((is_tag, start, close, no_output)) = tokens.next(i) else {
            break;
        };
        let Some(close) = close else {
            i = start + 2;
            if is_tag && no_output {
                break;
            }
            continue;
        };
        let end = close + 2;
        i = end;
        emit(&mut pieces, &mut pos, start, depth == 0);
        if !is_tag && !output_fill.is_empty() && depth == 0 {
            pieces.push_str(output_fill);
            pieces.push_str(&blank(&src[start + output_fill.len()..end]));
            pos = end;
        } else {
            emit(&mut pieces, &mut pos, end, false);
        }
        if !is_tag {
            continue;
        }
        let body_start = if src.as_bytes().get(start + 2) == Some(&b'-') {
            start + 3
        } else {
            start + 2
        };
        let name = STMT_NAME
            .captures(py_slice(src, body_start, close))
            .map_or("", |h| h.get(1).unwrap().as_str());
        if depth > 0 {
            depth += i64::from(name == "comment") - i64::from(name == "endcomment");
        } else if name == "comment" {
            depth = 1;
        } else if (name == "raw" || name == "doc" || (drop_schema && name == "schema"))
            && let Some(span) = ends.find(end, &format!("end{name}"))
        {
            emit(&mut pieces, &mut pos, span.0, name == "raw");
            emit(&mut pieces, &mut pos, span.1, false);
            i = span.1;
        }
    }
    emit(&mut pieces, &mut pos, n, depth == 0);
    pieces
}

/// The extraction context of a theme JSON file: the collector rooted at its
/// theme (a file outside one keeps its parent).
pub(crate) fn collector(path: &Path, root: &Path) -> Collector {
    Collector::new(path, root)
}

/// Settings of `config/settings_schema.json` in upstream's order.
pub(crate) fn settings_schema_items(root: &Path) -> SettingIds {
    settings_schema(root)
        .map(|ids| ids.to_vec())
        .unwrap_or_default()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A theme path that is a link out of the root is not probed as a file
    /// of the theme; a real file inside is.
    #[test]
    fn probe_file_refuses_a_link_out_of_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("theme");
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::write(base.join("target.svg"), "x").unwrap();
        std::os::unix::fs::symlink(base.join("target.svg"), root.join("assets/target.svg"))
            .unwrap();
        std::fs::write(root.join("assets/inside.svg"), "x").unwrap();
        let collector = Collector::new(&root.join("a.liquid"), &root);
        assert!(!collector.probe_file(&root.join("assets/target.svg")));
        assert!(collector.probe_file(&root.join("assets/inside.svg")));
    }

    /// Upstream's search: every occurrence of each needle, overlapping
    /// ones included, by offset.
    fn searched(text: &str, needles: &[String]) -> Vec<(usize, usize)> {
        let mut out = vec![];
        for (index, needle) in needles.iter().enumerate() {
            let mut from = 0;
            while let Some(p) = text.get(from..).and_then(|t| t.find(needle.as_str())) {
                out.push((from + p, index));
                from += p + 1;
            }
        }
        out.sort_unstable();
        out
    }

    /// The one-pass key search finds exactly what a search per key finds,
    /// escaped quotes, keys inside other strings and unclosed strings
    /// included.
    #[test]
    fn key_occurrences_match_a_search_per_key() {
        let needles: Vec<String> = ["a", "a\"", "b\\\"t:a", "\"t:a", "", "x.y"]
            .iter()
            .map(|k| serde_json::to_string(&format!("t:{k}")).unwrap())
            .collect();
        let texts = [
            r#"{"label": "t:a", "info": "t:x.y"}"#,
            r#"{"note": "use \"t:a", "k": "t:a\"", "m": "t:"}"#,
            r#""t:a""t:a" "\"t:a" "t:b\\\"t:a" \\"t:a" "t:a"#,
            r#"{"info": "\"t:\"t:\"t:a\"t:\"", "label": "t:a"} "t:x.y""#,
            r#""t:""t:a"\"t:a\""t:x.y"#,
            "",
            "\"t:",
            "\\\"t:a\"",
        ];
        for text in texts {
            assert_eq!(
                json_string_hits(text, &needles),
                searched(text, &needles),
                "{text}"
            );
        }
        // Every arrangement of a few pieces.
        let pieces = ["\"t:", "a", "\\", "\"", "x.y", "\\\""];
        let mut texts = vec![String::new()];
        for _ in 0..5 {
            texts = texts
                .iter()
                .flat_map(|t| pieces.iter().map(move |p| format!("{t}{p}")))
                .collect();
            for text in &texts {
                assert_eq!(
                    json_string_hits(text, &needles),
                    searched(text, &needles),
                    "{text}"
                );
            }
        }
    }

    /// A theme at `base` (`layout/theme.liquid`, `snippets/card.liquid`)
    /// and `base/<page>` rendering the card.
    fn theme_with_page(base: &Path, page: &str) -> PathBuf {
        let write = |rel: &str, text: &str| {
            let path = base.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        };
        write("layout/theme.liquid", "{{ content_for_layout }}\n");
        write("snippets/card.liquid", "<div>card</div>\n");
        write(page, "{% render 'card' %}\n")
    }

    fn imports(out: &Value) -> bool {
        out["edges"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|e| e["relation"] == "imports")
    }

    /// An extraction root named through a link bounds the theme search for
    /// a file named by its real path below it, as one named by its own path
    /// does; with no root named, the theme folder above is found.
    #[cfg(unix)]
    #[test]
    fn a_named_root_spelled_through_a_link_bounds_the_theme_root() {
        let _serial = crate::extractors::parse_cache::test_serial();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let page = theme_with_page(&base, "sections/page.liquid");
        std::os::unix::fs::symlink(base.join("sections"), base.join("alias")).unwrap();
        let file = |path: &Path, root: Option<&Path>| {
            let mut request = json!({"action": "file", "path": path.to_string_lossy()});
            if let Some(root) = root {
                request["root"] = json!(root.to_string_lossy());
            }
            crate::extract::dispatch(&request).unwrap()
        };
        let unnamed = file(&page, None);
        assert!(imports(&unnamed), "no root named: {unnamed}");
        for (path, root) in [
            (page.clone(), base.join("alias")),
            (base.join("alias/page.liquid"), base.join("sections")),
            (base.join("alias/page.liquid"), base.join("alias")),
        ] {
            let out = file(&path, Some(&root));
            assert!(!imports(&out), "{path:?} under {root:?}: {out}");
        }
    }

    /// Whether a root is named belongs to the extraction that named it: an
    /// unnamed extraction of a folder keeps its repository bound while
    /// another thread's extraction names the same folder.
    #[test]
    fn a_root_named_on_another_thread_does_not_bound_an_unnamed_extraction() {
        let _serial = crate::extractors::parse_cache::test_serial();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let repo = base.join("repo");
        for folder in [".git/objects", ".git/refs"] {
            std::fs::create_dir_all(repo.join(folder)).unwrap();
        }
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let page = theme_with_page(&repo, "sub/sections/page.liquid");
        let sections = repo.join("sub/sections");
        let run = || {
            crate::extract::extract(
                std::slice::from_ref(&page),
                &crate::extract::ExtractOptions {
                    use_cache: false,
                    parallel: false,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let alone = run();
        assert!(imports(&alone), "alone: {alone}");
        let (held, hold) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let beside = std::thread::scope(|scope| {
            scope.spawn(move || {
                let _named = crate::fsutil::name_root(&sections);
                held.send(()).unwrap();
                let _ = released.recv();
            });
            hold.recv().unwrap();
            let out = run();
            release.send(()).unwrap();
            out
        });
        assert!(imports(&beside), "beside a named run: {beside}");
    }

    /// A folder git takes for a repository.
    fn git_repository(root: &Path) {
        for folder in [".git/objects", ".git/refs"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    }

    /// With an outer folder and a repository inside it scanned at once, the
    /// repository bounds the theme search for its own files, whichever scan
    /// began first and whether either was begun through a link: the theme
    /// folder above it, in the outer folder, is not found.
    #[cfg(unix)]
    #[test]
    fn the_deepest_of_nested_scans_bounds_the_theme_root() {
        let _serial = crate::extractors::parse_cache::test_serial();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let outer = base.join("outer");
        let inner = outer.join("inner");
        git_repository(&outer);
        git_repository(&inner);
        let page = theme_with_page(&outer, "inner/sections/page.liquid");
        std::os::unix::fs::symlink(&outer, base.join("link_outer")).unwrap();
        std::os::unix::fs::symlink(&inner, base.join("link_inner")).unwrap();
        {
            let _outer = fsutil::begin_scan(&outer);
            assert_eq!(find_theme_root(&page), Some(outer.clone()), "outer alone");
        }
        for (first, second) in [
            (outer.clone(), base.join("link_inner")),
            (base.join("link_outer"), base.join("link_inner")),
            (base.join("link_inner"), outer.clone()),
            (outer.clone(), inner.clone()),
        ] {
            let _first = fsutil::begin_scan(&first);
            let _second = fsutil::begin_scan(&second);
            assert_eq!(find_theme_root(&page), None, "{first:?} then {second:?}");
        }
    }

    /// A file that cannot itself be resolved (a link loop) under an
    /// extraction root named through a link is still bounded by that root:
    /// the theme folder above it is not found. With no root named it is.
    #[cfg(unix)]
    #[test]
    fn an_unresolvable_file_under_a_named_root_is_still_bounded() {
        let _serial = crate::extractors::parse_cache::test_serial();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        theme_with_page(&base, "sections/page.liquid");
        std::os::unix::fs::symlink(base.join("sections"), base.join("alias")).unwrap();
        let looped = base.join("sections/loop.liquid");
        std::os::unix::fs::symlink("loop.liquid", &looped).unwrap();
        assert!(
            fsutil::resolve_missing(&looped).is_err(),
            "the loop resolves"
        );
        assert_eq!(
            find_theme_root(&looped),
            Some(base.clone()),
            "no root named"
        );
        let _named = fsutil::name_root(&base.join("alias"));
        assert_eq!(find_theme_root(&looped), None, "named through a link");
    }
}
