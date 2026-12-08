// Adapted from Graphify 0.9.103 (16218bfc), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/bash.py
//! Complete Graphify Bash extraction, including source-path inference and call provenance.

#[derive(Clone, Copy)]
pub struct EdgeEvidence<'a> {
    pub line: usize,
    pub inferred: bool,
    pub context: Option<&'a str>,
    pub target_file: Option<&'a str>,
}
use super::base::{file_stem, make_id, read_text};
use crate::{Result, fsutil, io_compat, path_syntax, paths, regex_compat::compile, security};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::LazyLock,
};
use tree_sitter::Node;
static LEADING_EXPANSION: LazyLock<Regex> =
    LazyLock::new(|| compile(r"^(?:(?:\$\{[^}]*\}|\$[A-Za-z_][A-Za-z0-9_]*)/?)+"));
static SOURCE_DIRNAME: LazyLock<Regex> =
    LazyLock::new(|| compile(r#"\$\(dirname\s+"\$\{?([A-Za-z_][A-Za-z0-9_]*)\}?"\)"#));
static LEADING_VAR: LazyLock<Regex> =
    LazyLock::new(|| compile(r"^\$\{([A-Za-z_][A-Za-z0-9_]*)[^}]*\}|^\$([A-Za-z_][A-Za-z0-9_]*)"));
static IDENTIFIER: LazyLock<Regex> = LazyLock::new(|| compile(r"^[A-Za-z_][A-Za-z0-9_]*$"));
static DIRNAME_IDIOM: LazyLock<Regex> = LazyLock::new(|| compile(r"dirname[^)]*\)((?:/\.\.)*)"));
/// The literal path after the idiom's closing `&& pwd)` (Graphify 0.9.123,
/// #5560): `"$(cd "$(dirname "$0")/.." && pwd)/lib/x"` -> `/lib/x`.
static PWD_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| compile(r"&&\s*pwd\s*\)((?:/[A-Za-z0-9._-]+)+)/?$"));
/// The same, written inline in a `source` argument (#5562).
static INLINE_PWD_PATH: LazyLock<Regex> =
    LazyLock::new(|| compile(r"&&\s*pwd\s*\)/((?:[A-Za-z0-9._-]+/)*[A-Za-z0-9._-]+)$"));
/// A path in the script's own folder, `$(dirname "$0")/x.sh` (#5575).
static DIRNAME_PATH: LazyLock<Regex> = LazyLock::new(|| {
    compile(concat!(
        r#"^\$\(dirname\s+"?\$(?:0|\{0\}|BASH_SOURCE|\{BASH_SOURCE(?:\[0\])?\})"?\s*\)"#,
        r"/((?:[A-Za-z0-9._-]+/)*[A-Za-z0-9._-]+)$",
    ))
});
/// `$VAR/rest` or `${VAR}/rest` (ffc38121).
static VAR_PATH: LazyLock<Regex> =
    LazyLock::new(|| compile(r"^\$(?:\{(\w+)\}|(\w+))/([\w.-]+(?:/[\w.-]+)*)$"));
/// Keywords that open a branch or loop body; never a callee (#5572).
const KEYWORDS: &[&str] = &["if", "then", "elif", "else", "do", "while", "until"];
/// `_bash_inline_script_dir_path` (#5562): the file a `source` argument
/// names with the script-dir idiom inline, as in
/// `. "$(cd "$(dirname "$0")/.." && pwd)/lib/x.sh"`; a `..` in the literal
/// path after it is not followed.
fn inline_script_dir_path(raw: &str, script_dir: &Path) -> Option<PathBuf> {
    if !raw.starts_with("$(cd ") || !raw.contains("dirname") {
        return None;
    }
    if !raw.contains("BASH_SOURCE") && !raw.contains("$0") {
        return None;
    }
    let tail = INLINE_PWD_PATH.captures(raw)?;
    if tail[1].split('/').any(|s| s == "..") {
        return None;
    }
    let hops = DIRNAME_IDIOM
        .captures(raw)
        .map_or(0, |c| c[1].matches("..").count());
    let mut base = script_dir.to_path_buf();
    for _ in 0..hops {
        base = parent(&base);
    }
    Some(base.join(&tail[1]))
}
const SOURCE_COMMANDS: &[&str] = &["source", "."];
const RUNNERS: &[&str] = &["bash", "sh", "zsh", "ksh", "dash"];
/// Non-shell interpreters a pipeline orchestrator hands a script path to
/// (Graphify 0d2ade6, #3802): `python3 scripts/stage_one.py`, `node build.js`.
const SCRIPT_INVOKERS: &[&str] = &[
    "python", "python3", "python2", "node", "nodejs", "ruby", "perl",
];
const INVOKABLE_SCRIPT_EXTENSIONS: &[&str] = &[".py", ".js", ".mjs", ".cjs", ".rb", ".pl", ".sh"];
fn trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'))
}
fn parent(path: &Path) -> PathBuf {
    let mut parts = path_syntax::posix_parts(&fsutil::path_string(path));
    if !path_syntax::posix_name(&parts).is_empty() {
        parts.pop();
    }
    PathBuf::from(path_syntax::posix_join(&parts))
}
fn resolve(path: &Path) -> Result<PathBuf> {
    fsutil::resolve_missing(path).map_err(crate::Error::from)
}
pub fn bash_source_suffix(raw: &str, allow_dotdot: bool) -> Option<String> {
    let stripped = LEADING_EXPANSION.replacen(raw, 1, "");
    let suffix = stripped.trim_start_matches('/');
    if suffix.is_empty()
        || suffix.contains('$')
        || (!allow_dotdot && suffix.split('/').any(|s| s == ".."))
    {
        None
    } else {
        Some(suffix.into())
    }
}
/// Whether `target` is `ceiling` or below it, as normalised text. On
/// Windows `normpath` writes `/`, so the platform separator cannot be used
/// to compare ([`fsutil::lexically_within`] takes both, and case).
pub fn within_tree(ceiling: &Path, target: &Path) -> bool {
    fsutil::lexically_within(ceiling, target)
}
pub fn bash_assignment_base(value: &str, script_dir: &Path) -> Option<PathBuf> {
    bash_assignment_base_with(value, script_dir, None)
}
/// [`bash_assignment_base`] with the folders earlier top-level assignments
/// gave their variables (Graphify 0.9.124, #5563): `"$ROOT/lib"` names
/// `lib` below a tracked ROOT, when no command substitution is present.
pub fn bash_assignment_base_with(
    value: &str,
    script_dir: &Path,
    var_bases: Option<&HashMap<String, PathBuf>>,
) -> Option<PathBuf> {
    let value = trim(value).trim_matches(['\'', '"']);
    if value.is_empty() {
        return None;
    }
    if value.contains("dirname") && (value.contains("BASH_SOURCE") || value.contains("$0")) {
        let count = DIRNAME_IDIOM
            .captures(value)
            .map_or(0, |c| c[1].matches("..").count());
        let mut base = script_dir.to_path_buf();
        for _ in 0..count {
            base = parent(&base);
        }
        // A literal suffix after `pwd)` names a folder below that base
        // (#5560); one with `..` leaves the base at the idiom's folder.
        if let Some(tail) = PWD_SUFFIX.captures(value)
            && !tail[1].split('/').any(|s| s == "..")
        {
            base = base.join(tail[1].trim_start_matches('/'));
        }
        return Some(base);
    }
    if value.contains('`') || value.contains("$(") {
        return None;
    }
    if value.contains('$') {
        let bases = var_bases.filter(|b| !b.is_empty())?;
        let captured = LEADING_VAR.captures(value)?;
        let name = captured.get(1).or_else(|| captured.get(2))?.as_str();
        let base = bases.get(name)?;
        let sub = value[captured.get(0)?.end()..].trim_start_matches('/');
        if sub.contains('$') {
            return None;
        }
        return Some(if sub.is_empty() {
            base.clone()
        } else {
            PathBuf::from(paths::normpath(&fsutil::path_string(&base.join(sub))))
        });
    }
    let candidate = PathBuf::from(value);
    Some(if candidate.is_absolute() {
        candidate
    } else {
        script_dir.join(candidate)
    })
}
fn children(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    (0..node.child_count()).filter_map(move |i| node.child(i))
}
fn inside_expansion(node: Node<'_>) -> bool {
    let mut current = node.parent();
    while let Some(n) = current {
        if matches!(n.kind(), "command_substitution" | "process_substitution") {
            return true;
        }
        current = n.parent();
    }
    false
}
/// Whether a command emits call edges (Graphify 0.9.123, #5561): a `$(fn)`
/// used as a statement's command name and process substitutions do not;
/// anywhere else (an assignment, an argument, a test) a `$(fn)` runs fn.
fn call_allowed(node: Node<'_>) -> bool {
    let mut current = node.parent();
    while let Some(n) = current {
        match n.kind() {
            "process_substitution" => return false,
            "command_substitution" if n.parent().is_some_and(|p| p.kind() == "command_name") => {
                return false;
            }
            _ => (),
        }
        current = n.parent();
    }
    true
}
/// The folders (absolute text) and the blocked variables at one `source`
/// line (#5563).
type Site = (serde_json::Map<String, Value>, Vec<String>);
struct Extractor<'tree, 'source> {
    source: &'source [u8],
    path: PathBuf,
    path_text: String,
    stem: String,
    file: String,
    entry: String,
    nodes: Vec<Value>,
    edges: Vec<Value>,
    raw_calls: Vec<Value>,
    bash_sources: Vec<Value>,
    /// `source` lines through a variable this script does not set
    /// (Graphify 0.9.124, #5563), bound later through a caller's folders.
    bash_var_sources: Vec<Value>,
    raw_seen: HashSet<(String, String)>,
    seen: HashSet<String>,
    bodies: Vec<(String, Option<Node<'tree>>)>,
    defined: HashSet<String>,
    /// Top-level variables and their folders, in source order (#5563).
    var_bases: HashMap<String, PathBuf>,
    /// Variables a top-level line set to something untracked or unset: a
    /// caller's folder for them does not reach this script past that line.
    blocked_vars: HashSet<String>,
    /// Variables unset, set empty or set outside the allowed tree: not
    /// even the script-dir guess is tried for them.
    unsafe_vars: HashSet<String>,
    /// `source` lines inside function bodies, read after the whole file.
    deferred_sources: Vec<(String, usize)>,
    /// Top-level assignments for script invocations (ffc38121): the end
    /// byte of the assignment and its folder; None when assigned more than
    /// once or not a tracked folder.
    invocation_bases: HashMap<String, (usize, Option<PathBuf>)>,
    /// The scan root ([`super::markdown::active_scan_root`]), absolute, and
    /// where it resolves to: the tree a path this script names must stay in.
    root: Option<PathBuf>,
    real_root: Option<PathBuf>,
}
impl<'tree> Extractor<'tree, '_> {
    /// Whether a path this script names may be looked at (Graphify 0.9.105,
    /// GHSA-g6c9-j4vm-mwq4): inside the scan root when one is known, else
    /// not a UNC path ([`fsutil::is_unc_like`]). Purely lexical: no
    /// filesystem call, so a refused path is never touched.
    fn allowed(&self, path: &Path) -> bool {
        let absolute = crate::detect_ignore::absolute_lexical(path);
        match &self.root {
            Some(root) => {
                within_tree(root, &absolute)
                    || self
                        .real_root
                        .as_deref()
                        .is_some_and(|real| within_tree(real, &absolute))
            }
            None => !fsutil::is_unc_like(path) && !fsutil::is_unc_like(&absolute),
        }
    }
    /// `candidate` resolved, when it is [`Extractor::allowed`] both before
    /// and after its symlinks are followed.
    fn probe(&self, candidate: &Path) -> Option<PathBuf> {
        if !self.allowed(candidate) {
            return None;
        }
        let resolved = resolve(candidate).ok()?;
        self.allowed(&resolved).then_some(resolved)
    }
    fn node(&mut self, id: &str, label: &str, line: usize, kind: &str) {
        if !id.is_empty() && self.seen.insert(id.into()) {
            self.nodes.push(json!({"id":id,"label":label,"file_type":"code","source_file":self.path_text,"source_location":format!("L{line}"),"metadata":security::sanitize_metadata(Some(&json!({"language":"bash","kind":kind})))}));
        }
    }
    fn edge(&mut self, source: &str, target: &str, relation: &str, context: EdgeEvidence<'_>) {
        let EdgeEvidence {
            line,
            inferred,
            context,
            target_file,
        } = context;

        if source.is_empty() || target.is_empty() || source == target {
            return;
        }
        let mut edge = json!({"source":source,"target":target,"relation":relation,"confidence":if inferred{"INFERRED"}else{"EXTRACTED"},"source_file":self.path_text,"source_location":format!("L{line}"),"weight":1.0});
        if let Some(c) = context {
            edge["context"] = c.into();
        }
        if let Some(file) = target_file {
            edge["target_file"] = file.into();
        }
        self.edges.push(edge);
    }
    fn literal(&self, node: Node<'tree>) -> Option<String> {
        let text = read_text(node, self.source);
        let mut raw = trim(&text);
        if raw.is_empty() {
            return None;
        }
        if (raw.starts_with('\'') && raw.ends_with('\''))
            || (raw.starts_with('"') && raw.ends_with('"'))
        {
            raw = if raw.len() == 1 {
                ""
            } else {
                &raw[1..raw.len() - 1]
            };
        }
        if ["$", "`", "$(", "<(", ">", "|", ";", "&"]
            .iter()
            .any(|token| raw.contains(token))
        {
            None
        } else {
            Some(raw.into())
        }
    }
    fn function_name(&self, node: Node<'tree>) -> Option<String> {
        children(node)
            .find(|n| n.kind() == "word")
            .and_then(|n| self.literal(n))
    }
    fn prescan(&mut self, node: Node<'tree>) {
        if node.kind() == "function_definition"
            && let Some(name) = self.function_name(node).filter(|s| !s.is_empty())
        {
            self.defined.insert(name);
        }
        for child in children(node) {
            self.prescan(child);
        }
    }
    /// `_anchorable_base_str` (Graphify 0.9.124, #5563): the absolute
    /// spelling of a variable's folder that may be handed to the scripts
    /// this one sources: never a UNC path, and inside the scan root (or
    /// where it resolves to) when one is known. Purely lexical.
    fn anchorable_base(&self, base: &Path) -> Option<PathBuf> {
        let absolute = crate::detect_ignore::absolute_lexical(base);
        if fsutil::is_unc_like(base) || fsutil::is_unc_like(&absolute) {
            return None;
        }
        self.allowed(&absolute).then_some(absolute)
    }
    /// `_snapshot_var_state`: the folders (absolute text) and the blocked
    /// variables at a `source` line; a folder that may not be handed on
    /// counts as blocked.
    fn snapshot(&self) -> Site {
        let mut bases = serde_json::Map::new();
        let mut blocked = self.blocked_vars.clone();
        let mut names = self.var_bases.keys().collect::<Vec<_>>();
        names.sort();
        for name in names {
            match self.anchorable_base(&self.var_bases[name]) {
                Some(base) => {
                    bases.insert(name.clone(), fsutil::path_string(&base).into());
                }
                None => {
                    blocked.insert(name.clone());
                }
            }
        }
        let mut blocked = blocked.into_iter().collect::<Vec<_>>();
        blocked.sort();
        (bases, blocked)
    }
    /// `_record_top_level_assignment` (#5563).
    fn record_assignment(&mut self, assignment: Node<'tree>) {
        let Some(name_node) = assignment.child_by_field_name("name") else {
            return;
        };
        let text = read_text(name_node, self.source);
        let name = trim(&text).to_string();
        if name.is_empty() {
            return;
        }
        let Some(value) = assignment.child_by_field_name("value") else {
            self.var_bases.remove(&name);
            self.blocked_vars.insert(name.clone());
            self.unsafe_vars.insert(name);
            return;
        };
        let rhs = read_text(value, self.source);
        let base = bash_assignment_base_with(&rhs, &parent(&self.path), Some(&self.var_bases));
        match base {
            Some(base) if self.anchorable_base(&base).is_none() => {
                self.var_bases.remove(&name);
                self.blocked_vars.insert(name.clone());
                self.unsafe_vars.insert(name);
            }
            Some(base) => {
                self.var_bases.insert(name.clone(), base);
                self.blocked_vars.remove(&name);
                self.unsafe_vars.remove(&name);
            }
            None => {
                // `NAME=$NAME` and `NAME=${NAME:-x}` keep what a caller gave.
                let keeps = Regex::new(&format!(
                    r#"^["']?\$\{{?{}(?::?-[^}}]*)?\}}?["']?$"#,
                    regex::escape(&name)
                ))
                .is_ok_and(|keeps| keeps.is_match(rhs.trim()));
                if !keeps {
                    self.var_bases.remove(&name);
                    self.blocked_vars.insert(name.clone());
                    self.unsafe_vars.remove(&name);
                }
            }
        }
    }
    /// `_apply_unset` (#5563): `unset NAME...` forgets the variables;
    /// `unset -f` names functions.
    fn apply_unset(&mut self, tokens: &[Option<String>]) {
        if tokens.iter().any(|t| t.as_deref() == Some("-f")) {
            return;
        }
        for name in tokens.iter().flatten() {
            if !name.starts_with('-') && IDENTIFIER.is_match(name) {
                self.var_bases.remove(name);
                self.blocked_vars.insert(name.clone());
                self.unsafe_vars.insert(name.clone());
            }
        }
    }
    fn site_entry(
        &self,
        mut entry: Value,
        site: &Site,
    ) -> Value {
        if !site.0.is_empty() {
            entry["var_bases"] = Value::Object(site.0.clone());
        }
        if !site.1.is_empty() {
            entry["blocked_vars"] = json!(site.1);
        }
        entry
    }
    fn import_resolved(
        &mut self,
        resolved: &Path,
        record: &str,
        line: usize,
        inferred: bool,
        site: &Site,
    ) {
        let target = fsutil::path_string(resolved);
        let id = make_id([target.as_str()]);
        self.edge(
            &self.file.clone(),
            &id,
            "imports_from",
            EdgeEvidence {
                line,
                inferred,
                context: Some("import"),
                target_file: Some(&target),
            },
        );
        let entry = self.site_entry(
            json!({"target_path":record,"source_file":self.path_text,"source_location":format!("L{line}")}),
            site,
        );
        self.bash_sources.push(entry);
    }
    /// A `source` line through a variable this script does not track
    /// (#5563): recorded for the cross-file pass, with the file the
    /// script-dir guess found, if any.
    fn record_var_source(
        &mut self,
        variable: &str,
        suffix: &str,
        dirname: bool,
        fallback: Option<&Path>,
        line: usize,
        site: &Site,
    ) {
        let mut entry = self.site_entry(
            json!({"var_name":variable,"suffix":suffix,"dirname":dirname,"source_file":self.path_text,"source_location":format!("L{line}")}),
            site,
        );
        if let Some(fallback) = fallback {
            entry["fallback_target_path"] = fsutil::path_string(fallback).into();
        }
        self.bash_var_sources.push(entry);
    }
    /// `_process_source_command` (Graphify 0.9.124, #5563). Every path is
    /// checked by [`Extractor::allowed`] / [`Extractor::probe`] before it is
    /// looked at, and only then by `inputs::exists` / `inputs::is_file`.
    fn source_command(&mut self, raw: &str, line: usize) -> Result<()> {
        let site = self.snapshot();
        let script_dir = parent(&self.path);
        if raw.starts_with(['.', '/']) {
            if let Some(resolved) = self.probe(&script_dir.join(raw))
                && crate::inputs::exists(&resolved)
            {
                self.import_resolved(&resolved, raw, line, false, &site);
            }
        } else if raw.contains('$') {
            let dirname = SOURCE_DIRNAME
                .captures(raw)
                .filter(|c| c.get(0).unwrap().start() == 0);
            // The script-dir idiom inline, with no variable (#5562).
            if let Some(inline) = inline_script_dir_path(raw, &script_dir) {
                if let Some(resolved) = self.probe(&inline)
                    && crate::inputs::is_file(&resolved)
                {
                    let record = fsutil::path_string(&resolved);
                    self.import_resolved(&resolved, &record, line, true, &site);
                }
            } else if let Some(captured) = dirname {
                let variable = captured[1].to_string();
                let tracked = self.var_bases.get(&variable).cloned();
                let base = match &tracked {
                    Some(base) => parent(base),
                    None => parent(&script_dir),
                };
                let suffix = raw[captured.get(0).unwrap().end()..].trim_start_matches('/');
                if !suffix.is_empty() && !suffix.contains('$') && !suffix.split('/').any(|s| s == "..")
                {
                    let mut found = None;
                    if (tracked.is_some() || !self.unsafe_vars.contains(&variable))
                        && self.allowed(&base)
                        && let Some(resolved) = self.probe(&base.join(suffix))
                        && crate::inputs::is_file(&resolved)
                    {
                        let record = fsutil::path_string(&resolved);
                        self.import_resolved(&resolved, &record, line, true, &site);
                        found = Some(resolved);
                    }
                    if tracked.is_none() && !self.blocked_vars.contains(&variable) {
                        self.record_var_source(
                            &variable,
                            suffix,
                            true,
                            found.as_deref(),
                            line,
                            &site,
                        );
                    }
                }
            } else {
                let variable = LEADING_VAR
                    .captures(raw)
                    .and_then(|c| c.get(1).or_else(|| c.get(2)))
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_default();
                let tracked = if variable.is_empty() {
                    None
                } else {
                    self.var_bases.get(&variable).cloned()
                };
                let mut fallback = None;
                if let Some(suffix) = bash_source_suffix(raw, tracked.is_some())
                    && (tracked.is_some() || !self.unsafe_vars.contains(&variable))
                {
                    let base = tracked.clone().unwrap_or_else(|| script_dir.clone());
                    let candidate = base.join(&suffix);
                    let (resolved, ceiling) = if tracked.is_some() {
                        (
                            (self.allowed(&base) && self.allowed(&candidate)).then(|| {
                                PathBuf::from(paths::normpath(&fsutil::path_string(&candidate)))
                            }),
                            parent(&base),
                        )
                    } else {
                        (self.probe(&candidate), base.clone())
                    };
                    if let Some(resolved) = resolved
                        && within_tree(&ceiling, &resolved)
                        && self.allowed(&resolved)
                        && crate::inputs::is_file(&resolved)
                    {
                        let record = fsutil::path_string(&resolved);
                        self.import_resolved(&resolved, &record, line, true, &site);
                        if tracked.is_none() {
                            fallback = Some(resolved);
                        }
                    }
                }
                if !variable.is_empty()
                    && tracked.is_none()
                    && !self.blocked_vars.contains(&variable)
                    && let Some(suffix) = bash_source_suffix(raw, true)
                {
                    self.record_var_source(
                        &variable,
                        &suffix,
                        false,
                        fallback.as_deref(),
                        line,
                        &site,
                    );
                }
            }
        } else {
            let sibling = if raw.is_empty() {
                None
            } else {
                self.probe(&script_dir.join(raw))
                    .filter(|sibling| crate::inputs::is_file(sibling))
            };
            if let Some(sibling) = sibling {
                self.import_resolved(&sibling, raw, line, true, &site);
            } else {
                let id = make_id([raw]);
                if !id.is_empty() {
                    self.edge(
                        &self.file.clone(),
                        &id,
                        "imports",
                        EdgeEvidence {
                            line,
                            inferred: false,
                            context: Some("import"),
                            target_file: None,
                        },
                    );
                }
            }
        }
        Ok(())
    }
    fn command(&mut self, node: Node<'tree>, parent_id: &str) -> Result<()> {
        if inside_expansion(node) {
            return Ok(());
        }
        let Some(name_node) = node.child_by_field_name("name").or_else(|| node.child(0)) else {
            return Ok(());
        };
        let command = self.literal(name_node);
        let args = children(node)
            .filter(|n| matches!(n.kind(), "word" | "string" | "concatenation") && *n != name_node)
            .collect::<Vec<_>>();
        let line = node.start_position().row + 1;
        let is_defined = command.as_ref().is_some_and(|s| self.defined.contains(s));
        if command
            .as_deref()
            .is_some_and(|s| SOURCE_COMMANDS.contains(&s))
            && !is_defined
        {
            if let Some(arg) = args.first() {
                let raw = read_text(*arg, self.source);
                let raw = trim(&raw).trim_matches(['\'', '"']).to_string();
                if parent_id == self.file {
                    self.source_command(&raw, line)?;
                } else {
                    // Inside a function body: read after the whole file.
                    self.deferred_sources.push((raw, line));
                }
            }
        } else if command.as_deref() == Some("unset")
            && !is_defined
            && node.parent().is_some_and(|p| p.kind() == "program")
        {
            let tokens = args.iter().map(|a| self.literal(*a)).collect::<Vec<_>>();
            self.apply_unset(&tokens);
        } else if !is_defined {
            let runner =
                command.as_deref().is_some_and(|s| RUNNERS.contains(&s)) && !args.is_empty();
            let operand = if runner { args[0] } else { name_node };
            if let Some(resolved) = self.invoked_script(operand, runner) {
                let mut target = resolved.clone();
                if !self.path.is_absolute() {
                    let cwd = resolve(&std::env::current_dir().map_err(crate::Error::from)?)?;
                    if let Ok(relative) = resolved.strip_prefix(cwd) {
                        target = relative.to_path_buf();
                    }
                }
                let target = fsutil::path_string(&target);
                let id = make_id([target.as_str()]) + "__entry";
                let caller = if parent_id == self.file {
                    self.entry.clone()
                } else {
                    parent_id.into()
                };
                self.edge(
                    &caller,
                    &id,
                    "calls",
                    EdgeEvidence {
                        line,
                        inferred: false,
                        context: Some("script_invocation"),
                        target_file: Some(&target),
                    },
                );
            }
        }
        // A script run through a non-shell interpreter, or through a bare
        // variable standing in for one (`"$PYTHON" stage.py`), is a real
        // dependency on that file; independent of the `.sh` handling above.
        let known_interpreter = command
            .as_deref()
            .is_some_and(|s| SCRIPT_INVOKERS.contains(&s))
            && !is_defined;
        let word = read_text(name_node, self.source);
        let mut word = trim(&word);
        if let Some(quote) = word.chars().next().filter(|c| matches!(c, '\'' | '"'))
            && word.ends_with(quote)
        {
            word = word.get(1..word.len().saturating_sub(1)).unwrap_or("");
        }
        // A bare interpreter variable has no path separator: `"$DIR/run.sh"
        // x.py` runs run.sh with x.py as its argument (Graphify 0110d96).
        let interpreter_variable = command.is_none()
            && word.starts_with('$')
            && !word.contains("$(")
            && !word.contains('/');
        if (known_interpreter || interpreter_variable)
            && let Some(arg) = args.first()
            && let Some(raw) = self
                .literal(*arg)
                .filter(|raw| INVOKABLE_SCRIPT_EXTENSIONS.iter().any(|e| raw.ends_with(e)))
            && let Some(resolved) = self.probe(&parent(&self.path).join(&raw))
            && crate::inputs::is_file(&resolved)
        {
            let mut target = resolved.clone();
            if !self.path.is_absolute() {
                let cwd = resolve(&std::env::current_dir().map_err(crate::Error::from)?)?;
                if let Ok(relative) = resolved.strip_prefix(cwd) {
                    target = relative.to_path_buf();
                }
            }
            let target = fsutil::path_string(&target);
            let mut id = make_id([target.as_str()]);
            if resolved.extension().is_some_and(|e| e == "sh") {
                id += "__entry";
            }
            let caller = if parent_id == self.file {
                self.entry.clone()
            } else {
                parent_id.into()
            };
            self.edge(
                &caller,
                &id,
                "invokes",
                EdgeEvidence {
                    line,
                    inferred: true,
                    context: Some("script_invocation"),
                    target_file: Some(&target),
                },
            );
        }
        Ok(())
    }
    /// `invoked_script` (Graphify 0.9.123: 8b196afa #5575, ffc38121,
    /// 4c8f0c76): the script a command runs. A literal operand is a path
    /// beside this script; `$(dirname "$0")/x.sh` is one in its own folder;
    /// `$VAR/x` uses the folder a single earlier top-level assignment gave
    /// VAR; a direct `$X/x.sh` keeps the script-dir guess. An extensionless
    /// operand needs a `/` and a bash or sh shebang. Every candidate passes
    /// [`Extractor::probe`] and `inputs::is_file`.
    fn invoked_script(&self, operand: Node<'tree>, runner: bool) -> Option<PathBuf> {
        let mut raw = self.literal(operand);
        let full = read_text(operand, self.source);
        let mut word: &str = &full;
        let mut base = parent(&self.path);
        if raw.is_none() {
            word = word.strip_prefix('"').unwrap_or(word);
            word = word.strip_suffix('"').unwrap_or(word);
            if let Some(own) = DIRNAME_PATH
                .captures(word)
                .filter(|c| !c[1].split('/').any(|s| s == ".."))
            {
                raw = Some(own[1].to_string());
            } else if let Some(m) = VAR_PATH.captures(word)
                && let Some(entry) = self
                    .invocation_bases
                    .get(m.get(1).or_else(|| m.get(2)).unwrap().as_str())
            {
                let (offset, tracked) = entry;
                let tracked = tracked.as_ref()?;
                if *offset >= operand.start_byte() || m[3].split('/').any(|s| s == "..") {
                    return None;
                }
                base = tracked.clone();
                raw = Some(m[3].to_string());
            } else if !runner && word.starts_with('$') && word.ends_with(".sh") {
                raw = bash_source_suffix(word, false);
            }
        }
        let raw = raw.filter(|r| !r.is_empty())?;
        if !raw.ends_with(".sh") {
            // A bare command is looked up on PATH: only an extensionless
            // path operand is inspected.
            let has_suffix =
                !crate::path_syntax::suffix(raw.rsplit('/').next().unwrap_or("")).is_empty();
            if has_suffix || raw.starts_with('-') || !word.contains('/') {
                return None;
            }
        }
        let resolved = self.probe(&base.join(&raw))?;
        if !crate::inputs::is_file(&resolved) {
            return None;
        }
        if !raw.ends_with(".sh")
            && !matches!(
                crate::detect_types::shebang_interpreter(&resolved).as_deref(),
                Some("bash" | "sh")
            )
        {
            return None;
        }
        Some(resolved)
    }
    fn walk(&mut self, node: Node<'tree>, parent_id: &str) -> Result<()> {
        if node.kind() == "function_definition" {
            if let Some(name) = self.function_name(node).filter(|s| !s.is_empty()) {
                let id = make_id([self.stem.as_str(), name.as_str()]);
                let line = node.start_position().row + 1;
                self.node(&id, &format!("{name}()"), line, "bash_function");
                // Its file defines it, inside another function's body too,
                // as bash does (#5573).
                self.edge(
                    &self.file.clone(),
                    &id,
                    "defines",
                    EdgeEvidence {
                        line,
                        inferred: false,
                        context: None,
                        target_file: None,
                    },
                );
                self.defined.insert(name);
                let body = children(node).find(|n| n.kind() == "compound_statement");
                self.bodies.push((id.clone(), body));
                if let Some(body) = body {
                    self.walk(body, &id)?;
                }
            }
            return Ok(());
        }
        if matches!(node.kind(), "variable_assignment" | "variable_assignments") {
            // Top-level assignments, in source order (#5563).
            if node.parent().is_some_and(|p| p.kind() == "program") {
                if node.kind() == "variable_assignment" {
                    self.record_assignment(node);
                } else {
                    for child in children(node).filter(|n| n.kind() == "variable_assignment") {
                        self.record_assignment(child);
                    }
                }
            }
            for child in children(node) {
                self.walk(child, parent_id)?;
            }
            return Ok(());
        }
        if node.kind() == "unset_command" {
            if node.parent().is_some_and(|p| p.kind() == "program") {
                let tokens = children(node)
                    .filter(|c| matches!(c.kind(), "word" | "variable_name"))
                    .map(|c| Some(trim(&read_text(c, self.source)).to_string()))
                    .collect::<Vec<_>>();
                self.apply_unset(&tokens);
            }
            return Ok(());
        }
        if node.kind() == "command" {
            return self.command(node, parent_id);
        }
        if node.kind() == "declaration_command" {
            if node.parent().is_some_and(|n| n.kind() == "program") {
                for child in children(node).filter(|n| n.kind() == "variable_assignment") {
                    if let Some(name) = child.child_by_field_name("name") {
                        let text = read_text(name, self.source);
                        let name = trim(&text);
                        if !name.is_empty() {
                            let id = make_id([self.stem.as_str(), name]);
                            let line = child.start_position().row + 1;
                            self.node(&id, name, line, "code");
                            self.edge(
                                &self.file.clone(),
                                &id,
                                "defines",
                                EdgeEvidence {
                                    line,
                                    inferred: false,
                                    context: None,
                                    target_file: None,
                                },
                            );
                        }
                    }
                    self.record_assignment(child);
                }
            }
            return Ok(());
        }
        for child in children(node) {
            self.walk(child, parent_id)?;
        }
        Ok(())
    }
    fn walk_calls(
        &mut self,
        node: Node<'tree>,
        caller: &str,
        seen: &mut HashSet<(String, String)>,
    ) {
        for child in children(node) {
            if child.kind() == "function_definition" {
                continue;
            }
            if child.kind() == "command"
                && call_allowed(child)
                && let Some(name_node) =
                    child.child_by_field_name("name").or_else(|| child.child(0))
                && let Some(name) = self
                    .literal(name_node)
                    .and_then(|name| {
                        // A line of assignments read with the next line's
                        // keyword as one command (#5572): the call is the
                        // first word after it, a `!` aside.
                        if KEYWORDS.contains(&name.as_str()) {
                            children(child)
                                .find(|w| w.kind() == "word" && read_text(*w, self.source) != "!")
                                .and_then(|w| self.literal(w))
                        } else {
                            Some(name)
                        }
                    })
                    .filter(|s| !s.is_empty())
            {
                if self.defined.contains(&name) {
                    let target = make_id([self.stem.as_str(), name.as_str()]);
                    if !target.is_empty() && seen.insert((caller.into(), target.clone())) {
                        self.edge(
                            caller,
                            &target,
                            "calls",
                            EdgeEvidence {
                                line: child.start_position().row + 1,
                                inferred: false,
                                context: Some("call"),
                                target_file: None,
                            },
                        );
                    }
                } else if !SOURCE_COMMANDS.contains(&name.as_str())
                    && !RUNNERS.contains(&name.as_str())
                    && self.raw_seen.insert((caller.into(), name.clone()))
                {
                    self.raw_calls.push(json!({"language":"bash","callee":name,"caller_nid":caller,"source_file":self.path_text,"source_location":format!("L{}",child.start_position().row+1)}));
                }
            }
            self.walk_calls(child, caller, seen);
        }
    }
}
pub fn extract_bash(path: &Path) -> Result<Value> {
    let source = match super::base::read_source_bytes(path, true) {
        Ok(s) => s,
        Err(error) => {
            return Ok(json!({"nodes":[],"edges":[],"error":io_compat::read_error(&error,path)}));
        }
    };
    let mut parser = tree_sitter::Parser::new();
    if let Err(error) = parser.set_language(&tree_sitter_bash::LANGUAGE.into()) {
        return Ok(json!({"nodes":[],"edges":[],"error":error.to_string()}));
    }
    let Some(tree) = parser.parse(&source, None) else {
        return Ok(json!({"nodes":[],"edges":[],"error":"Bash parse cancelled"}));
    };
    let text = fsutil::path_string(path);
    let parts = path_syntax::posix_parts(&text);
    let name = path_syntax::posix_name(&parts);
    let file = make_id([text.as_str()]);
    let entry = file.clone() + "__entry";
    let mut ex = Extractor {
        source: &source,
        path: path.into(),
        path_text: text,
        stem: file_stem(path),
        file: file.clone(),
        entry: entry.clone(),
        nodes: vec![],
        edges: vec![],
        raw_calls: vec![],
        bash_sources: vec![],
        bash_var_sources: vec![],
        raw_seen: HashSet::new(),
        seen: HashSet::new(),
        bodies: vec![],
        defined: HashSet::new(),
        var_bases: HashMap::new(),
        blocked_vars: HashSet::new(),
        unsafe_vars: HashSet::new(),
        deferred_sources: vec![],
        invocation_bases: HashMap::new(),
        root: None,
        real_root: None,
    };
    if let Some(root) = super::markdown::active_scan_root() {
        let root = crate::detect_ignore::absolute_lexical(&root);
        ex.real_root = fsutil::resolve_missing(&root).ok();
        ex.root = Some(root);
    }
    ex.node(&file, name, 1, "file");
    ex.node(&entry, &format!("{name} script"), 1, "bash_entrypoint");
    ex.edge(
        &file,
        &entry,
        "contains",
        EdgeEvidence {
            line: 1,
            inferred: false,
            context: None,
            target_file: None,
        },
    );
    ex.prescan(tree.root_node());
    for assignment in children(tree.root_node()).filter(|n| n.kind() == "variable_assignment") {
        // Script invocations read each top-level assignment once; a
        // repeated one makes the folder uncertain (ffc38121).
        if let Some(name) = assignment.child_by_field_name("name") {
            let text = read_text(name, &source);
            let name = trim(&text);
            if !name.is_empty() {
                let base = assignment.child_by_field_name("value").and_then(|value| {
                    bash_assignment_base(&read_text(value, &source), &parent(path))
                });
                let repeated = ex.invocation_bases.contains_key(name);
                ex.invocation_bases.insert(
                    name.into(),
                    (assignment.end_byte(), if repeated { None } else { base }),
                );
            }
        }
    }
    // `var_bases` is tracked in source order inside `walk` (#5563), so each
    // `source` line sees the folders set before it; `source` lines inside
    // function bodies see the state at the end of the file.
    ex.walk(tree.root_node(), &file)?;
    for (raw, line) in std::mem::take(&mut ex.deferred_sources) {
        ex.source_command(&raw, line)?;
    }
    ex.walk_calls(tree.root_node(), &entry, &mut HashSet::new());
    for (caller, body) in ex.bodies.clone() {
        if let Some(body) = body {
            ex.walk_calls(body, &caller, &mut HashSet::new());
        }
    }
    Ok(
        json!({"nodes":ex.nodes,"edges":ex.edges,"raw_calls":ex.raw_calls,"bash_sources":ex.bash_sources,"bash_var_sources":ex.bash_var_sources}),
    )
}
#[cfg(test)]
mod tests {
    /// `within_tree` compares normalised text, which uses `/` on Windows too.
    #[test]
    fn within_tree_takes_the_platform_spelling() {
        use std::path::Path;
        let (root, inside, beside) = if cfg!(windows) {
            (r"C:\repo", r"C:\Repo\lib\a.sh", r"C:\repository\a.sh")
        } else {
            ("/repo", "/repo/lib/a.sh", "/repository/a.sh")
        };
        assert!(super::within_tree(Path::new(root), Path::new(inside)));
        assert!(super::within_tree(Path::new(root), Path::new(root)));
        assert!(!super::within_tree(Path::new(root), Path::new(beside)));
    }
    #[test]
    fn grammar_matches_pinned_reference() {
        let l: tree_sitter::Language = tree_sitter_bash::LANGUAGE.into();
        assert_eq!(l.node_kind_count(), 280);
        assert_eq!(l.parse_state_count(), 7571);
        assert_eq!(l.abi_version(), 15);
    }
}
