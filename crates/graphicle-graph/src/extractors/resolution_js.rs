// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/resolution.py
//! JS/TS module, workspace, package exports and JSONC resolution.
use super::{base::make_id, resolution_paths::resolve_cached};
use crate::{Result, fsutil, par::held};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};

pub(crate) type SourceCorpus = Arc<BTreeSet<PathBuf>>;
thread_local! {
    static SOURCE_CORPUS: RefCell<Option<SourceCorpus>> = const { RefCell::new(None) };
}
pub(crate) struct CorpusGuard(Option<SourceCorpus>);
impl Drop for CorpusGuard {
    fn drop(&mut self) {
        SOURCE_CORPUS.with(|scope| scope.replace(self.0.take()));
    }
}
pub(crate) fn source_corpus(paths: &[PathBuf]) -> SourceCorpus {
    Arc::new(paths.iter().map(|p| absolute(p)).collect())
}
pub(crate) fn enter_source_corpus(corpus: Option<SourceCorpus>) -> CorpusGuard {
    CorpusGuard(SOURCE_CORPUS.with(|scope| scope.replace(corpus)))
}
/// The corpus this thread resolves against, for handing to worker threads.
pub(crate) fn current_source_corpus() -> Option<SourceCorpus> {
    SOURCE_CORPUS.with(|scope| scope.borrow().clone())
}
fn source_file(path: &Path) -> bool {
    crate::inputs::is_file(path)
        && SOURCE_CORPUS.with(|scope| {
            scope
                .borrow()
                .as_ref()
                .is_none_or(|files| files.contains(&absolute(path)))
        })
}

pub type Aliases = BTreeMap<String, Vec<String>>;
static ALIASES: LazyLock<Mutex<BTreeMap<PathBuf, Aliases>>> = LazyLock::new(Default::default);
static BASES: LazyLock<Mutex<BTreeMap<PathBuf, Option<PathBuf>>>> = LazyLock::new(Default::default);
type PackageImports = BTreeMap<PathBuf, Option<(PathBuf, Value)>>;
static IMPORTS: LazyLock<Mutex<PackageImports>> = LazyLock::new(Default::default);
const MAX_RESOLUTION_JS_CACHE: usize = 4096;
pub fn clear() {
    held(&ALIASES).clear();
    held(&BASES).clear();
    held(&IMPORTS).clear();
    held(&super::models::WORKSPACE_PACKAGE_CACHE).clear();
    super::resolution_paths::clear_paths();
}
fn absolute(p: &Path) -> PathBuf {
    resolve_cached(p).unwrap_or_else(|_| p.to_path_buf())
}
pub fn norm(p: &Path) -> PathBuf {
    if normal_verbatim(p) {
        return p.to_path_buf();
    }
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if out.file_name().is_some_and(|s| s != "..") {
                    out.pop();
                } else if !out.has_root() {
                    out.push("..");
                }
            }
            _ => out.push(c.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}
/// Whether `p` is a verbatim Windows path (`\\?\C:\x`) that is normal as it
/// is spelled. Joining a path to a verbatim one drops its `.` and `..` already,
/// and std rebuilds a verbatim path whole for each part pushed onto it, so
/// [`norm`] would take minutes over an import path of thousands of folders.
fn normal_verbatim(p: &Path) -> bool {
    cfg!(windows)
        && p.to_str()
            .and_then(|text| text.strip_prefix(r"\\?\"))
            .is_some_and(|rest| {
                !rest.contains('/')
                    && rest
                        .split('\\')
                        .all(|part| !matches!(part, "" | "." | ".."))
            })
}
/// `_JS_RESOLVE_EXTS`: suffixes appended to an import specifier, in order.
pub const JS_RESOLVE_EXTS: &[&str] = &[
    ".ts", ".tsx", ".mts", ".cts", ".svelte", ".ejs", ".js", ".jsx", ".mjs", ".cjs",
];
/// `_JS_INDEX_FILES`: directory index files, in order.
pub const JS_INDEX_FILES: &[&str] = &[
    "index.ts",
    "index.tsx",
    "index.svelte",
    "index.ejs",
    "index.js",
    "index.jsx",
    "index.mjs",
];
/// A candidate the JS/TS passes read: its effective suffix (a project
/// declaration included, #2961) is a JS-family one.
fn js_family(path: &Path) -> bool {
    super::models::JS_CACHE_BYPASS_SUFFIXES
        .contains(&crate::rcfile::effective_suffix(path).as_str())
}
/// `_resolve_js_import_path`: the exact file, the `.ts`/`.tsx` source of a
/// `.js` (`.ts`, then `.tsx`) or `.jsx` specifier, the specifier with a JS
/// suffix appended (native suffixes before project-declared ones), then a
/// directory index.
pub fn resolve_js_import_path(p: &Path) -> PathBuf {
    let p = norm(p);
    if source_file(&p) {
        return p;
    }
    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
    // `.js` may spell a `.ts` or a `.tsx` source (#3486), `.jsx` a `.tsx` one.
    let mapped: &[&str] = match ext {
        "js" => &["ts", "tsx"],
        "jsx" => &["tsx"],
        _ => &[],
    };
    for ext in mapped {
        let q = p.with_extension(ext);
        if source_file(&q) && js_family(&q) {
            return q;
        }
    }
    let declared = super::resolution_paths::declared_language_suffixes(JS_RESOLVE_EXTS);
    let name = p.file_name().unwrap_or_default().to_string_lossy();
    for ext in JS_RESOLVE_EXTS
        .iter()
        .copied()
        .chain(declared.iter().map(String::as_str))
    {
        let q = p.with_file_name(format!("{name}{ext}"));
        if source_file(&q) && js_family(&q) {
            return q;
        }
    }
    if crate::inputs::is_dir(&p) {
        for name in JS_INDEX_FILES {
            let q = p.join(name);
            if source_file(&q) && js_family(&q) {
                return q;
            }
        }
        for ext in &declared {
            let q = p.join(format!("index{ext}"));
            if source_file(&q) {
                return q;
            }
        }
    }
    // A `.d.ts` declaration, tried last so a path that resolves to an
    // implementation keeps its target (Graphify 0.9.121, #5472).
    let declaration = p.with_file_name(format!("{name}.d.ts"));
    if source_file(&declaration) && js_family(&declaration) {
        return declaration;
    }
    if crate::inputs::is_dir(&p) {
        let declaration = p.join("index.d.ts");
        if source_file(&declaration) && js_family(&declaration) {
            return declaration;
        }
    }
    p
}
pub fn strip_jsonc(text: &str) -> String {
    static COMMENT_OR_STR: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#"(?s)"(?:\\.|[^"\\])*"|/\*.*?\*/|//[^\n]*"#).unwrap());
    static TRAILING_COMMA: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r",(\s*[}\]])").unwrap());
    let stripped = COMMENT_OR_STR.replace_all(text, |c: &regex::Captures<'_>| {
        super::base::checkpoint();
        if c[0].starts_with('"') {
            c[0].to_string()
        } else {
            String::new()
        }
    });
    TRAILING_COMMA.replace_all(&stripped, "$1").into_owned()
}
pub fn read_json_config(p: &Path) -> Option<Value> {
    crate::inputs::content(p);
    let raw = fsutil::read_text_lossy(p).ok()?;
    serde_json::from_str::<Value>(&raw)
        .or_else(|_| serde_json::from_str(&strip_jsonc(&raw)))
        .ok()
        .filter(Value::is_object)
}
/// The most configurations that extend one another, one behind the other,
/// whose aliases are read; the ones behind them are left out.
const MAX_EXTENDS: usize = 100;
pub fn read_tsconfig_aliases(p: &Path, base: &Path, seen: &mut BTreeSet<PathBuf>) -> Aliases {
    tsconfig_aliases_at(p, base, seen, 0)
}
fn tsconfig_aliases_at(
    p: &Path,
    base: &Path,
    seen: &mut BTreeSet<PathBuf>,
    depth: usize,
) -> Aliases {
    if depth >= MAX_EXTENDS || !seen.insert(p.to_path_buf()) {
        return Aliases::new();
    }
    let Some(data) = read_json_config(p) else {
        return Aliases::new();
    };
    let mut out = Aliases::new();
    let parents: Vec<&str> = match &data["extends"] {
        Value::String(s) => vec![s],
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    };
    for parent in parents {
        if parent.is_empty() || parent.starts_with('@') {
            continue;
        }
        let mut q = absolute(&base.join(parent));
        if q.extension().is_none() {
            q.set_extension("json");
        }
        if crate::inputs::exists(&q) {
            let parent = q.parent().unwrap_or(base);
            out.extend(tsconfig_aliases_at(&q, parent, seen, depth + 1));
        }
    }
    // `references` (the `tsc -b` solution layout, #3745): a root config with
    // `"files": []` keeps every `paths` block in referenced project configs.
    // Each merges like another parent; this config's own `paths` still win,
    // and the shared `seen` set guards reference cycles too.
    for reference in data["references"].as_array().into_iter().flatten() {
        let Some(path) = reference["path"].as_str().filter(|p| !p.is_empty()) else {
            continue;
        };
        let mut q = absolute(&base.join(path));
        if crate::inputs::is_dir(&q) {
            q = q.join("tsconfig.json");
        } else if q.extension().is_none() {
            q.set_extension("json");
        }
        if crate::inputs::exists(&q) {
            let parent = q.parent().unwrap_or(base);
            out.extend(tsconfig_aliases_at(&q, parent, seen, depth + 1));
        }
    }
    let paths_base = base.join(
        data["compilerOptions"]["baseUrl"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("."),
    );
    if let Some(paths) = data["compilerOptions"]["paths"].as_object() {
        for (alias, targets) in paths {
            if let Some(targets) = targets.as_array() {
                let targets: Vec<String> = targets
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        paths_base
                            .join(s)
                            .components()
                            .collect::<PathBuf>()
                            .to_string_lossy()
                            .into_owned()
                    })
                    .collect();
                if !targets.is_empty() {
                    out.insert(alias.clone(), targets);
                }
            }
        }
    }
    out
}
fn scan_boundary() -> Option<PathBuf> {
    super::engine::active_scan_root()
        .or_else(super::markdown::active_scan_root)
        .map(|r| absolute(&r))
}

pub fn find_js_config(start: &Path) -> Option<(PathBuf, PathBuf)> {
    let start = absolute(start);
    let boundary = scan_boundary();
    for dir in start.ancestors() {
        if let Some(b) = &boundary
            && !dir.starts_with(b)
        {
            break;
        }
        for name in ["tsconfig.json", "jsconfig.json"] {
            let p = dir.join(name);
            if crate::inputs::exists(&p) {
                return Some((p, dir.to_path_buf()));
            }
        }
    }
    None
}
pub fn load_tsconfig_aliases(start: &Path) -> Aliases {
    let Some((p, dir)) = find_js_config(start) else {
        return Aliases::new();
    };
    let mut cache = held(&ALIASES);
    if cache.len() >= MAX_RESOLUTION_JS_CACHE && !cache.contains_key(&p) {
        cache.clear();
    }
    cache
        .entry(p.clone())
        .or_insert_with(|| read_tsconfig_aliases(&p, &dir, &mut BTreeSet::new()))
        .clone()
}
pub fn load_tsconfig_base_url(start: &Path) -> Option<PathBuf> {
    let (p, dir) = find_js_config(start)?;
    let mut cache = held(&BASES);
    if cache.len() >= MAX_RESOLUTION_JS_CACHE && !cache.contains_key(&p) {
        cache.clear();
    }
    cache
        .entry(p.clone())
        .or_insert_with(|| {
            read_json_config(&p).and_then(|d| {
                d["compilerOptions"]["baseUrl"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(|s| norm(&dir.join(s)))
            })
        })
        .clone()
}
pub fn match_tsconfig_alias(raw: &str, pattern: &str) -> Option<((i64, i64), String, bool)> {
    let len = pattern.chars().count() as i64;
    if pattern.contains('*') {
        if pattern.matches('*').count() != 1 {
            return None;
        }
        let (pre, suf) = pattern.split_once('*')?;
        if !raw.starts_with(pre) || !raw.ends_with(suf) || raw.len() < pre.len() + suf.len() {
            return None;
        }
        return Some((
            (1, -(pre.chars().count() as i64)),
            raw[pre.len()..raw.len() - suf.len()].into(),
            true,
        ));
    }
    if raw == pattern {
        return Some(((0, -len), String::new(), false));
    }
    let pre = pattern.trim_end_matches('/');
    if !pre.is_empty() && raw.starts_with(&format!("{pre}/")) {
        return Some((
            (2, -(pre.chars().count() as i64)),
            raw[pre.len()..].trim_start_matches('/').into(),
            false,
        ));
    }
    None
}
pub fn resolve_tsconfig_alias(
    raw: &str,
    aliases: &Aliases,
    base: Option<&Path>,
) -> Option<PathBuf> {
    let best = aliases
        .iter()
        .filter_map(|(p, t)| match_tsconfig_alias(raw, p).map(|(s, c, w)| (s, c, w, t)))
        .min_by_key(|v| v.0);
    let Some((_, captured, wild, targets)) = best else {
        return base
            .map(|b| resolve_js_import_path(&b.join(raw)))
            .filter(|p| crate::inputs::is_file(p));
    };
    let mut first = None;
    for target in targets {
        let p = if wild {
            PathBuf::from(if captured.is_empty() {
                target.clone()
            } else {
                target.replacen('*', &captured, 1)
            })
        } else {
            PathBuf::from(target).join(&captured)
        };
        let p = norm(&p);
        let resolved = resolve_js_import_path(&p);
        if crate::inputs::is_file(&resolved) {
            return Some(resolved);
        }
        if first.is_none() {
            first = Some(p);
        }
    }
    first
}
pub fn find_workspace_root(start: &Path) -> Option<PathBuf> {
    let start = absolute(start);
    start
        .ancestors()
        .find(|p| {
            crate::inputs::exists(&p.join("pnpm-workspace.yaml"))
                || read_json_config(&p.join("package.json"))
                    .is_some_and(|v| v.get("workspaces").is_some())
        })
        .map(Path::to_path_buf)
}
pub fn pnpm_workspace_globs(p: &Path) -> Vec<String> {
    crate::inputs::content(p);
    let mut out = vec![];
    let mut inside = false;
    for raw in fsutil::read_text_lossy(p).unwrap_or_default().lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with("packages:") {
            inside = true;
            continue;
        }
        if inside && line.starts_with('-') {
            // A `# comment` after the glob is dropped (Graphify 0.9.97,
            // #4681): a quoted value ends at its closing quote, and in an
            // unquoted one `#` starts a comment at the start or after
            // whitespace.
            let value = line[1..].trim();
            let v = match value.chars().next() {
                Some(quote @ ('\'' | '"')) => match value[1..].find(quote) {
                    Some(end) => value[1..1 + end].trim(),
                    None => continue,
                },
                _ => {
                    let cut = value
                        .char_indices()
                        .find(|&(i, c)| {
                            c == '#'
                                && (i == 0
                                    || value[..i]
                                        .chars()
                                        .next_back()
                                        .is_some_and(char::is_whitespace))
                        })
                        .map_or(value.len(), |(i, _)| i);
                    let kept = &value[..cut];
                    // `\s#`: the whitespace before `#` goes with the comment.
                    kept.trim()
                }
            };
            if !v.is_empty() && !v.starts_with('!') {
                out.push(v.into());
            }
            continue;
        }
        if inside && !raw.starts_with([' ', '\t']) {
            break;
        }
    }
    out
}
pub fn workspace_globs(root: &Path) -> Vec<String> {
    if crate::inputs::exists(&root.join("pnpm-workspace.yaml")) {
        return pnpm_workspace_globs(&root.join("pnpm-workspace.yaml"));
    }
    let d = read_json_config(&root.join("package.json")).unwrap_or(Value::Null);
    let v = if d["workspaces"].is_array() {
        &d["workspaces"]
    } else {
        &d["workspaces"]["packages"]
    };
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| !s.starts_with('!'))
        .map(str::to_string)
        .collect()
}
pub fn load_workspace_packages(start: &Path) -> BTreeMap<String, PathBuf> {
    let Some(root) = find_workspace_root(start) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for pat in workspace_globs(&root) {
        let paths: Vec<PathBuf> = if pat == "." || pat == "./" {
            vec![root.clone()]
        } else {
            match glob::glob(&root.join(&pat).to_string_lossy()) {
                Ok(g) => g.flatten().collect(),
                Err(e) => {
                    // A glob the matcher rejects is skipped (Graphify 0.9.97,
                    // #4681).
                    log::warn!("skipped workspace glob {pat:?} ({e})");
                    continue;
                }
            }
        };
        for p in paths {
            if let Some(d) = read_json_config(&p.join("package.json"))
                && let Some(name) = d["name"].as_str().filter(|s| !s.is_empty())
            {
                out.insert(name.into(), p);
            }
        }
    }
    out
}
pub fn importer_platform(start: &Path) -> Option<&'static str> {
    for p in start.components().rev() {
        let s = p.as_os_str().to_string_lossy().to_lowercase();
        if ["native", "mobile", "ios", "android", "react-native"].contains(&s.as_str()) {
            return Some("native");
        }
        if ["web", "browser", "desktop", "electron"].contains(&s.as_str()) {
            return Some("web");
        }
    }
    None
}
pub fn platform_variants(p: &Path, platform: Option<&str>) -> Vec<PathBuf> {
    let mut variants = vec![];
    if let Some(p) = platform.filter(|p| ["web", "native", "ios", "android"].contains(p)) {
        variants.push(p);
    }
    for p in ["web", "native", "ios", "android"] {
        if !variants.contains(&p) {
            variants.push(p);
        }
    }
    let stem = p.file_stem().unwrap_or_default().to_string_lossy();
    let ext = p
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    variants
        .into_iter()
        .map(|v| p.with_file_name(format!("{stem}.{v}{ext}")))
        .collect()
}
pub fn resolve_export_targets(value: &Value, platform: Option<&str>) -> Vec<String> {
    if let Some(s) = value.as_str() {
        return vec![s.into()];
    }
    let mut out = vec![];
    if value.is_object() {
        let conditions = if platform == Some("native") {
            vec![
                "react-native",
                "source",
                "import",
                "module",
                "svelte",
                "require",
                "default",
                "types",
            ]
        } else {
            vec![
                "source", "import", "module", "svelte", "require", "default", "types",
            ]
        };
        for c in conditions {
            out.extend(resolve_export_targets(&value[c], platform));
        }
    }
    out
}
fn exports_candidates(dir: &Path, targets: Vec<String>, platform: Option<&str>) -> Vec<PathBuf> {
    let mut out = vec![];
    for s in targets {
        let p = dir.join(s);
        if absolute(&p).starts_with(absolute(dir)) {
            out.push(p.clone());
            out.extend(platform_variants(&p, platform));
        }
    }
    out
}
/// `_with_source_twins` (Graphify 0.9.92, #4485): `exports` that point only into
/// build output (`"./dist/index.js"`) never name `src/`, and `dist/` is usually
/// ignored, so the import became an external stub. Each build-output target's
/// source twin (`dist/sub.js` -> `src/sub`) is appended, and for the root entry
/// `src/index` / `index` as the `main` path already does (#3834). They go
/// last: the workspace resolver prefers a file outside build output.
fn with_source_twins(dir: &Path, mut candidates: Vec<PathBuf>, root_entry: bool) -> Vec<PathBuf> {
    let mut extra: Vec<PathBuf> = vec![];
    for candidate in &candidates {
        let Ok(rel) = candidate.strip_prefix(dir) else {
            continue;
        };
        let parts = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        if parts.len() < 2 || !is_build_output_dir(&parts[0]) {
            continue;
        }
        let mut name = parts[parts.len() - 1].as_str();
        for suffix in [".d.ts", ".d.mts", ".d.cts", ".js", ".mjs", ".cjs"] {
            if let Some(stem) = name.strip_suffix(suffix) {
                name = stem;
                break;
            }
        }
        let mut inner = &parts[1..parts.len() - 1];
        // tsc without `rootDir` keeps the `src/` level (`dist/src/sub.js`):
        // dropping only the build folder gave `src/src/sub` (Graphify
        // 0.9.130, #5957).
        if inner.first().is_some_and(|p| p == "src") {
            inner = &inner[1..];
        }
        let mut twin = dir.join("src");
        for part in inner {
            twin.push(part);
        }
        twin.push(name);
        extra.push(twin);
    }
    if root_entry {
        extra.push(dir.join("src/index"));
        extra.push(dir.join("index"));
    }
    for path in extra {
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    }
    candidates
}
pub fn package_entry_candidates(dir: &Path, subpath: &str, platform: Option<&str>) -> Vec<PathBuf> {
    let d = read_json_config(&dir.join("package.json")).unwrap_or(Value::Null);
    let exports = &d["exports"];
    if !subpath.is_empty() {
        if let Some(obj) = exports.as_object() {
            let key = format!("./{subpath}");
            let targets = resolve_export_targets(&exports[&key], platform);
            if !targets.is_empty() {
                let c = exports_candidates(dir, targets, platform);
                if !c.is_empty() {
                    return with_source_twins(dir, c, false);
                }
            } else {
                for (pattern, value) in obj {
                    if pattern.matches('*').count() != 1 {
                        continue;
                    }
                    let (pre, suf) = pattern.split_once('*').unwrap();
                    if key.starts_with(pre)
                        && key.ends_with(suf)
                        && key.len() >= pre.len() + suf.len()
                    {
                        let cap = &key[pre.len()..key.len() - suf.len()];
                        let targets = resolve_export_targets(value, platform)
                            .into_iter()
                            .filter(|s| s.contains('*'))
                            .map(|s| s.replace('*', cap))
                            .collect();
                        let c = exports_candidates(dir, targets, platform);
                        if !c.is_empty() {
                            return with_source_twins(dir, c, false);
                        }
                    }
                }
            }
        }
        return vec![dir.join(subpath)];
    }
    if let Some(s) = exports.as_str() {
        return with_source_twins(dir, vec![dir.join(s)], true);
    }
    let targets = resolve_export_targets(&exports["."], platform);
    if !targets.is_empty() {
        return with_source_twins(dir, exports_candidates(dir, targets, platform), true);
    }
    let mut out = vec![];
    for k in ["svelte", "module", "main", "types"] {
        if let Some(s) = d[k].as_str() {
            out.push(dir.join(s));
        }
    }
    out.push(dir.join("src/index"));
    out.push(dir.join("index"));
    out
}
pub fn resolve_workspace_import(raw: &str, start: &Path) -> Option<PathBuf> {
    for (name, dir) in load_workspace_packages(start) {
        let sub = if raw == name {
            ""
        } else if let Some(s) = raw.strip_prefix(&format!("{name}/")) {
            s
        } else {
            continue;
        };
        // A built copy (`dist/`, `build/`, ...) is only a fallback for the
        // package's source entry (#3834).
        let mut build_fallback = None;
        // A declaration the entry did not name yields to source or build
        // output (Graphify 0.9.121, #5472).
        let mut declaration_fallback = None;
        for candidate in package_entry_candidates(&dir, sub, importer_platform(start)) {
            let p = resolve_js_import_path(&candidate);
            if source_file(&p) {
                if p != norm(&candidate)
                    && p.file_name()
                        .is_some_and(|n| n.to_string_lossy().ends_with(".d.ts"))
                {
                    declaration_fallback.get_or_insert(p);
                    continue;
                }
                if !build_output_path(&p, &dir) {
                    return Some(p);
                }
                build_fallback.get_or_insert(p);
            }
        }
        if build_fallback.is_some() || declaration_fallback.is_some() {
            return build_fallback.or(declaration_fallback);
        }
    }
    None
}
const BUILD_OUTPUT_DIRS: &[&str] = &["build", "dist", "dist-protected", "out", "target"];
/// `_is_build_output_dir` (Graphify 0.9.130, #5957): a build-output folder
/// name, a dot-prefixed one included (`.build/`, `.dist/`, `.out/`), so a
/// file built next to the source does not count as source and beat `src/`.
fn is_build_output_dir(name: &str) -> bool {
    BUILD_OUTPUT_DIRS.contains(&name)
        || name
            .strip_prefix('.')
            .is_some_and(|rest| BUILD_OUTPUT_DIRS.contains(&rest))
}
fn build_output_path(path: &Path, package_dir: &Path) -> bool {
    let path = crate::extractors::resolution::resolved(path);
    let dir = crate::extractors::resolution::resolved(package_dir);
    path.strip_prefix(&dir).is_ok_and(|rel| {
        rel.components()
            .next()
            .is_some_and(|c| is_build_output_dir(&c.as_os_str().to_string_lossy()))
    })
}
pub fn find_js_project_anchor(start: &Path) -> PathBuf {
    let p = absolute(start);
    let boundary = scan_boundary();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    for q in p.ancestors() {
        if let Some(b) = &boundary
            && !q.starts_with(b)
        {
            break;
        }
        if home.as_deref() == Some(q) {
            break;
        }
        if crate::inputs::is_file(&q.join("package.json"))
            || crate::inputs::is_file(&q.join("pnpm-workspace.yaml"))
        {
            return q.to_path_buf();
        }
    }
    for q in p.ancestors() {
        if let Some(b) = &boundary
            && !q.starts_with(b)
        {
            break;
        }
        if [".git", ".hg", ".svn"]
            .iter()
            .any(|s| crate::inputs::exists(&q.join(s)))
        {
            return q.to_path_buf();
        }
    }
    p
}
pub fn load_package_imports(start: &Path) -> Option<(PathBuf, Value)> {
    let p = absolute(start);
    let boundary = scan_boundary();
    let mut cache = held(&IMPORTS);
    if cache.len() >= MAX_RESOLUTION_JS_CACHE && !cache.contains_key(&p) {
        cache.clear();
    }
    cache
        .entry(p.clone())
        .or_insert_with(|| {
            for q in p.ancestors() {
                if let Some(b) = &boundary
                    && !q.starts_with(b)
                {
                    break;
                }
                let manifest = q.join("package.json");
                if crate::inputs::is_file(&manifest) {
                    return read_json_config(&manifest).and_then(|d| {
                        d.get("imports")
                            .filter(|v| v.as_object().is_some_and(|o| !o.is_empty()))
                            .map(|v| (q.to_path_buf(), v.clone()))
                    });
                }
            }
            None
        })
        .clone()
}
pub fn match_subpath_import(raw: &str, pattern: &str) -> Option<(i64, String, bool)> {
    if pattern.contains('*') {
        let ((_, score), capture, w) = match_tsconfig_alias(raw, pattern)?;
        Some((score, capture, w))
    } else if raw == pattern {
        Some((
            -(pattern.chars().count() as i64 + 1_000_000),
            String::new(),
            false,
        ))
    } else {
        None
    }
}
pub fn resolve_package_import(raw: &str, start: &Path) -> Option<PathBuf> {
    if !raw.starts_with('#') {
        return None;
    }
    let (dir, imports) = load_package_imports(start)?;
    let (_, capture, wild, v) = imports
        .as_object()?
        .iter()
        .filter(|(k, _)| k.starts_with('#'))
        .filter_map(|(k, v)| match_subpath_import(raw, k).map(|(s, c, w)| (s, c, w, v)))
        .min_by_key(|v| v.0)?;
    let mut target = resolve_export_targets(v, None).into_iter().next()?;
    if !target.starts_with("./") {
        return None;
    }
    if wild && !capture.is_empty() {
        target = target.replacen('*', &capture, 1);
    }
    let p = resolve_js_import_path(&dir.join(target));
    crate::inputs::is_file(&p).then_some(p)
}
pub fn resolve_js_module_path(raw: &str, start: Option<&Path>) -> Option<PathBuf> {
    let Some(start) = start else {
        return Some(resolve_js_import_path(Path::new(raw)));
    };
    if raw.starts_with('.') {
        // Strip ?query / #fragment before resolving, as bundlers do
        // (Graphify 0.9.98, #4860).
        let specifier = raw.split('#').next().unwrap_or("");
        let specifier = specifier.split('?').next().unwrap_or("");
        return Some(resolve_js_import_path(&start.join(specifier)));
    }
    let aliases = load_tsconfig_aliases(start);
    let base = load_tsconfig_base_url(start);
    // A matching alias whose targets all miss on disk yields a phantom
    // candidate. tsc then falls back to normal module resolution, so the
    // phantom is kept only as a last resort, after package imports and
    // workspace packages (Graphify 0.9.126, #5714).
    let mut alias_fallback = None;
    if let Some(p) = resolve_tsconfig_alias(raw, &aliases, base.as_deref()) {
        let alias_path = resolve_js_import_path(&p);
        if crate::inputs::is_file(&alias_path) {
            return Some(alias_path);
        }
        alias_fallback = Some(alias_path);
    }
    if let Some(p) = resolve_package_import(raw, start) {
        return Some(p);
    }
    if let Some(p) = resolve_workspace_import(raw, start) {
        return Some(p);
    }
    if alias_fallback.is_some() {
        return alias_fallback;
    }
    // Unmapped `@/` project-root convention fallback (#3357). Active only when
    // no tsconfig.json/jsconfig.json exists in the upward tree.
    if let Some(sub) = raw.strip_prefix("@/").filter(|s| !s.is_empty())
        && find_js_config(start).is_none()
    {
        let anchor = find_js_project_anchor(start);
        for p in [anchor.join("src").join(sub), anchor.join(sub)] {
            let p = resolve_js_import_path(&p);
            if crate::inputs::is_file(&p) {
                return Some(p);
            }
        }
    }
    None
}
pub fn resolve_js_import_target(raw: &str, source: &str) -> Option<(String, Option<PathBuf>)> {
    if raw.is_empty() {
        return None;
    }
    if let Some(p) = resolve_js_module_path(raw, Path::new(source).parent()) {
        return Some((make_id([p.to_string_lossy().as_ref()]), Some(p)));
    }
    if raw.ends_with('/') {
        return None;
    }
    let parts: Vec<_> = raw.split('/').collect();
    let package = if raw.starts_with('@') {
        parts.iter().take(2).copied().collect::<Vec<_>>().join("/")
    } else {
        parts[0].into()
    };
    Some((make_id(["ref", &package]), None))
}
pub fn resolve_lua_import_target(raw: &str, source: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let rel = raw.replace('.', "/");
    let start = Path::new(source).parent().unwrap_or(Path::new("."));
    for dir in start.ancestors().take(6) {
        for p in [
            dir.join(format!("{rel}.lua")),
            dir.join(format!("{rel}.luau")),
            dir.join(&rel).join("init.lua"),
            dir.join(&rel).join("init.luau"),
        ] {
            if crate::inputs::is_file(&p) {
                return make_id([p.to_string_lossy().as_ref()]);
            }
        }
    }
    make_id([raw])
}
pub fn vue_mask_non_script(src: &str) -> (String, Option<String>) {
    static SCRIPT_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?i)(<script\b(?:"[^"]*"|'[^']*'|[^>"'])*>)([\s\S]*?)(</script\s*>)"#)
            .unwrap()
    });
    static LANG_RE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#"(?i)\blang\s*=\s*['"]?([A-Za-z]+)['"]?"#).unwrap());
    let re = &*SCRIPT_RE;
    let lang_re = &*LANG_RE;
    let blank = |s: &str| {
        s.chars()
            .map(|c| if c == '\n' || c == '\r' { c } else { ' ' })
            .collect::<String>()
    };
    let (mut out, mut lang, mut pos) = (String::new(), None, 0);
    for cap in re.captures_iter(src) {
        let m = cap.get(0).unwrap();
        out.push_str(&blank(&src[pos..m.start()]));
        out.push_str(&blank(&cap[1]));
        out.push_str(&cap[2]);
        out.push_str(&blank(&cap[3]));
        pos = m.end();
        if lang.is_none() {
            lang = lang_re.captures(&cap[1]).map(|c| c[1].to_lowercase());
        }
    }
    out.push_str(&blank(&src[pos..]));
    (out, lang)
}
pub fn dispatch(r: &Value) -> Result<Value> {
    let action = r["action"].as_str().unwrap_or("");
    let text = r["text"].as_str().unwrap_or("");
    let path = Path::new(r["path"].as_str().unwrap_or("."));
    Ok(match action {
        "clear" => {
            clear();
            Value::Null
        }
        "strip_jsonc" => json!(strip_jsonc(text)),
        "resolve_js_import_path" => json!(resolve_js_import_path(path)),
        "read_json_config" => json!(read_json_config(path)),
        "find_js_config" => json!(find_js_config(path)),
        "aliases" => json!(load_tsconfig_aliases(path)),
        "base_url" => json!(load_tsconfig_base_url(path)),
        "workspace_root" => json!(find_workspace_root(path)),
        "workspace_globs" => json!(workspace_globs(path)),
        "workspace_packages" => json!(load_workspace_packages(path)),
        "platform" => json!(importer_platform(path)),
        "variants" => json!(platform_variants(path, r["platform"].as_str())),
        "export_targets" => json!(resolve_export_targets(&r["value"], r["platform"].as_str())),
        "package_entries" => json!(package_entry_candidates(path, text, r["platform"].as_str())),
        "workspace_import" => json!(resolve_workspace_import(text, path)),
        "anchor" => json!(find_js_project_anchor(path)),
        "package_imports" => json!(load_package_imports(path)),
        "package_import" => json!(resolve_package_import(text, path)),
        "module_path" => json!(resolve_js_module_path(text, Some(path))),
        "import_target" => json!(resolve_js_import_target(text, &path.to_string_lossy())),
        "lua_target" => json!(resolve_lua_import_target(text, &path.to_string_lossy())),
        "vue_mask" => json!(vue_mask_non_script(text)),
        "match_alias" => json!(match_tsconfig_alias(
            text,
            r["pattern"].as_str().unwrap_or("")
        )),
        "match_subpath" => json!(match_subpath_import(
            text,
            r["pattern"].as_str().unwrap_or("")
        )),
        "resolve_alias" => json!(resolve_tsconfig_alias(
            text,
            &serde_json::from_value(r["aliases"].clone()).map_err(crate::Error::from)?,
            r["base"].as_str().map(Path::new)
        )),
        _ => return Err(format!("Unknown JS resolution action: {action}").into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_verbatim_path_is_normalised_to_the_same_spelling() {
        let long = format!(r"\\?\C:\repo\{}b", r"a\".repeat(20_000));
        assert!(norm(Path::new(&long)) == Path::new(&long));
        for (path, expected) in [
            (r"\\?\C:\repo\a\b", r"\\?\C:\repo\a\b"),
            (r"\\?\C:\repo\a\..\b", r"\\?\C:\repo\b"),
            (r"\\?\C:\repo\.\b", r"\\?\C:\repo\b"),
            (r"\\?\C:\repo\a/b", r"\\?\C:\repo\a\b"),
            (r"\\?\C:\repo\a\\b", r"\\?\C:\repo\a\b"),
            (r"C:\repo\a\..\b", r"C:\repo\b"),
        ] {
            let normal = norm(Path::new(path));
            assert_eq!(normal.as_os_str(), expected, "{path}");
        }
    }

    #[test]
    fn workspace_candidates_skip_outputs_outside_the_corpus_and_scope_is_restored() {
        let _serial = super::super::parse_cache::test_serial();
        let temp = tempfile::tempdir().unwrap();
        // Plain on Windows (no `\\?\`), as the engine resolves paths.
        let root = crate::fsutil::plain(&temp.path().canonicalize().unwrap());
        let package = root.join("packages/lib");
        std::fs::create_dir_all(package.join("src")).unwrap();
        std::fs::create_dir_all(package.join("dist")).unwrap();
        std::fs::create_dir(root.join("app")).unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{"workspaces":["packages/*"]}"#,
        )
        .unwrap();
        std::fs::write(
            package.join("package.json"),
            r#"{"name":"@test/lib","main":"./dist/index.js","types":"./dist/index.d.ts"}"#,
        )
        .unwrap();
        let source = package.join("src/index.ts");
        let built = package.join("dist/index.js");
        for path in [&source, &built, &package.join("dist/index.d.ts")] {
            std::fs::write(path, "export const value = 1;").unwrap();
        }
        clear();
        let importer = root.join("app");
        // Graphify 0.9.74 (#3834): with both on disk the source entry wins
        // over the built `dist/` copy, which stays the fallback.
        assert_eq!(
            resolve_workspace_import("@test/lib", &importer),
            Some(source.clone())
        );
        {
            let _scope = enter_source_corpus(Some(source_corpus(std::slice::from_ref(&built))));
            assert_eq!(
                resolve_workspace_import("@test/lib", &importer),
                Some(built.clone())
            );
            {
                let _explicit =
                    enter_source_corpus(Some(source_corpus(std::slice::from_ref(&source))));
                assert_eq!(
                    resolve_workspace_import("@test/lib", &importer),
                    Some(source.clone())
                );
            }
            assert_eq!(
                resolve_workspace_import("@test/lib", &importer),
                Some(built.clone())
            );
        }
        {
            let _both = enter_source_corpus(Some(source_corpus(&[source.clone(), built.clone()])));
            assert_eq!(
                resolve_workspace_import("@test/lib", &importer),
                Some(source.clone())
            );
        }
        assert_eq!(
            resolve_workspace_import("@test/lib", &importer),
            Some(source)
        );
    }
}
