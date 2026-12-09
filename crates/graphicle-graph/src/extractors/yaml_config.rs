// Adapted from Graphify 0.9.128 (b2d70c5c), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/yaml_config.py
//! Structural YAML extraction (Graphify 0.9.95, #2214): `.yaml`/`.yml` files are
//! code. A file node plus `contains` edges to keys, the shape `extract_json`
//! gives JSON; every document of a multi-document stream is walked, data-shaped
//! YAML (a plain data array, an OpenAPI/Swagger spec, a JSON schema, a flat
//! all-scalar mapping) is skipped, and output is bounded (1 MiB, 500 pairs,
//! depth 6). Loading follows PyYAML's `safe_load_all` (`yaml_frontmatter`), so
//! a `!!python/...` or unknown tag is refused, never constructed.
use super::{
    base::{file_stem, make_id},
    yaml_frontmatter::{self, Loaded, Tree, TreeKind},
};
use crate::{fsutil, ids::normalize_id, io_compat, python_compat};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    path::{Path, PathBuf},
};

pub const YAML_MAX_BYTES: usize = 1_048_576;
const MAX_PAIRS: usize = 500;
const MAX_DEPTH: usize = 6;
/// Config/manifest file names worth structural extraction regardless of shape.
pub const CONFIG_YAML_NAMES: &[&str] = &[
    "values.yaml",
    "values.yml",
    "chart.yaml",
    "chart.yml",
    "docker-compose.yaml",
    "docker-compose.yml",
    "compose.yaml",
    "compose.yml",
    "kustomization.yaml",
    "kustomization.yml",
    "skaffold.yaml",
    "skaffold.yml",
    "serverless.yaml",
    "serverless.yml",
    "mkdocs.yaml",
    "mkdocs.yml",
    ".gitlab-ci.yml",
    ".gitlab-ci.yaml",
    ".pre-commit-config.yaml",
    "cloudbuild.yaml",
    "cloudbuild.yml",
    "pubspec.yaml",
    "environment.yml",
    "action.yml",
    "action.yaml",
    "catalog-info.yaml",
    ".travis.yml",
    "appveyor.yml",
    "azure-pipelines.yml",
];
/// Top-level keys that mark a config or manifest (Kubernetes, compose, CI,
/// Ansible, Helm, serverless).
pub const CONFIG_YAML_KEYS: &[&str] = &[
    "apiversion",
    "kind",
    "metadata",
    "spec",
    "services",
    "volumes",
    "networks",
    "jobs",
    "steps",
    "stages",
    "on",
    "workflows",
    "pipeline",
    "hosts",
    "tasks",
    "roles",
    "name",
    "version",
    "dependencies",
    "scripts",
    "resources",
    "provider",
    "functions",
];

/// Python's `str.casefold()`.
fn casefold(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for c in text.chars() {
        match crate::unicode15::CASEFOLD.binary_search_by_key(&c, |entry| entry.0) {
            Ok(index) => folded.push_str(crate::unicode15::CASEFOLD[index].1),
            Err(_) => folded.push(c),
        }
    }
    folded
}

/// `str(key)`: a non-finite float key reads `inf`, `-inf` or `nan`.
fn key_text(key: &Value) -> String {
    yaml_frontmatter::nonfinite_key(key)
        .map(str::to_owned)
        .unwrap_or_else(|| python_compat::string(key))
}

/// `str(key).casefold()` of a mapping's keys.
fn folded_keys(entries: &[(Value, Loaded)]) -> HashSet<String> {
    entries
        .iter()
        .map(|(key, _)| casefold(&key_text(key)))
        .collect()
}

fn structured(value: &Loaded) -> bool {
    matches!(value, Loaded::Seq(_) | Loaded::Map(_))
}

/// `_is_config_yaml`: a recognized config/manifest document worth extracting.
/// `key_texts` are a top-level mapping's keys as written (Graphify 0.9.97,
/// #4784): a workflow's `on:` constructs as the boolean `True`.
fn is_config_yaml(
    str_path: &str,
    name: &str,
    data: &Loaded,
    key_texts: Option<HashSet<String>>,
) -> bool {
    if CONFIG_YAML_NAMES.contains(&casefold(name).as_str()) {
        return true;
    }
    if casefold(str_path).contains("/.github/workflows/")
        || github_workflow_repo_root(Path::new(str_path)).is_some()
    {
        return true;
    }
    let entries = match data {
        // A top-level sequence is config only as an Ansible-style list of
        // plays or tasks; a plain data array is not.
        Loaded::Seq(items) => {
            return items.iter().any(|item| match item {
                Loaded::Map(entries) => {
                    let keys = folded_keys(entries);
                    ["hosts", "tasks", "roles"]
                        .iter()
                        .any(|key| keys.contains(*key))
                }
                _ => false,
            });
        }
        Loaded::Map(entries) => entries,
        Loaded::Other(_) => return false,
    };
    let keys = key_texts.unwrap_or_else(|| folded_keys(entries));
    if (keys.contains("openapi") || keys.contains("swagger")) && keys.contains("paths") {
        return false;
    }
    if keys.contains("$schema")
        && ["$defs", "definitions", "$id"]
            .iter()
            .any(|key| keys.contains(*key))
    {
        return false;
    }
    if CONFIG_YAML_KEYS.iter().any(|key| keys.contains(*key)) {
        return true;
    }
    // A mapping with a nested value is config-like; a flat all-scalar mapping
    // with no config key is a data bundle.
    entries.iter().any(|(_, value)| structured(value))
}

/// `dict.get(name)` for a string key.
fn get<'a>(entries: &'a [(Value, Loaded)], name: &str) -> Option<&'a Loaded> {
    entries
        .iter()
        .find(|(key, _)| key.as_str() == Some(name))
        .map(|(_, value)| value)
}

/// `_doc_label`: a stable label for one document of a multi-document stream.
fn doc_label(doc: &Loaded, index: usize) -> String {
    if let Loaded::Map(entries) = doc
        && let Some(Loaded::Other(Value::String(kind))) = get(entries, "kind")
        && !kind.is_empty()
    {
        if let Some(Loaded::Map(meta)) = get(entries, "metadata")
            && let Some(Loaded::Other(Value::String(name))) = get(meta, "name")
            && !name.is_empty()
        {
            return format!("{kind} {name}");
        }
        return kind.clone();
    }
    format!("doc {index}")
}

/// PyYAML's reader refuses a stream holding any character outside YAML's
/// printable set (`Reader.NON_PRINTABLE`), before loading anything.
fn non_printable(text: &str) -> Option<char> {
    text.chars().find(|&c| {
        !matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{7e}' | '\u{85}' | '\u{a0}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')
    })
}

/// PyYAML's scanner skips only spaces between tokens, so a tab where a token
/// would start is an error ("found character '\t' that cannot start any
/// token"); yaml-rust2 accepts tabs there. This finds the common case, a tab in
/// a line's leading whitespace, outside the content of a block scalar (`|`,
/// `>`) and outside a quoted scalar continued from an earlier line, where tabs
/// are text. Tabs as separation after a token (`key:\tvalue`) are not detected.
fn leading_tab_line(text: &str) -> Option<usize> {
    let mut block: Option<(usize, Option<usize>)> = None; // (parent indent, content indent)
    let mut quote: Option<char> = None;
    for (number, line) in text.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let spaces = line.len() - line.trim_start_matches(' ').len();
        let rest = &line[spaces..];
        if quote.is_none()
            && let Some((parent, content)) = block
        {
            let blank = rest.trim_matches([' ', '\t']).is_empty();
            match content {
                _ if blank => continue,
                None if spaces > parent => {
                    block = Some((parent, Some(spaces)));
                    continue;
                }
                Some(indent) if spaces >= indent => continue,
                _ => block = None,
            }
        }
        if quote.is_none() && rest.starts_with('\t') {
            return Some(number + 1);
        }
        // Quoted scalars opened on this line and still open at its end, and a
        // block indicator ending it.
        let mut previous = None::<char>;
        let mut chars = rest.chars().peekable();
        while let Some(c) = chars.next() {
            match quote {
                Some('\'') if c == '\'' => {
                    if chars.peek() == Some(&'\'') {
                        chars.next();
                    } else {
                        quote = None;
                    }
                }
                Some('"') if c == '\\' => {
                    chars.next();
                }
                Some('"') if c == '"' => quote = None,
                Some(_) => {}
                None if c == '#' && previous.is_none_or(|p| p == ' ' || p == '\t') => break,
                None if (c == '\'' || c == '"')
                    && previous.is_none_or(|p| matches!(p, ' ' | '\t' | '[' | '{' | ',')) =>
                {
                    quote = Some(c)
                }
                None => {}
            }
            if !c.is_whitespace() || quote.is_some() {
                previous = Some(c);
            } else {
                previous = Some(' ');
            }
        }
        if quote.is_none() {
            let code = rest
                .split(" #")
                .next()
                .unwrap_or(rest)
                .trim_end_matches([' ', '\t']);
            let indicator = code
                .trim_end_matches(|c: char| c.is_ascii_digit() || c == '+' || c == '-')
                .trim_end_matches(|c: char| c.is_ascii_digit() || c == '+' || c == '-');
            if (indicator.ends_with(" |")
                || indicator.ends_with(" >")
                || indicator == "|"
                || indicator == ">")
                && !code.starts_with('#')
            {
                block = Some((spaces, None));
            }
        }
    }
    None
}

/// `bytes.decode("utf-8", errors="ignore")`: invalid sequences are dropped.
fn decode_ignoring_errors(raw: &[u8]) -> String {
    let mut text = String::with_capacity(raw.len());
    for chunk in raw.utf8_chunks() {
        text.push_str(chunk.valid());
    }
    text
}

struct Walk {
    stem: String,
    path: String,
    nodes: Vec<Value>,
    edges: Vec<Value>,
    seen: HashSet<String>,
    pairs: usize,
}

impl Walk {
    fn node(&mut self, id: &str, label: &str, line: usize) {
        if !id.is_empty() && self.seen.insert(id.to_owned()) {
            self.nodes.push(json!({"id":id,"label":label,"file_type":"code","source_file":self.path,"source_location":format!("L{line}")}));
        }
    }
    fn edge(&mut self, source: &str, target: &str, line: usize) {
        if source.is_empty() || target.is_empty() || source == target {
            return;
        }
        self.edges.push(json!({"source":source,"target":target,"relation":"contains","confidence":"EXTRACTED","source_file":self.path,"source_location":format!("L{line}"),"weight":1.0}));
    }
    /// `walk`: keys become nodes under their parent; a list's structured items
    /// are walked under the list's own parent, with no index nodes. Once the
    /// pair budget is spent every mapping returns at its first key. It walks
    /// the composed tree: keys as written, each on its own line (Graphify
    /// 0.9.97, #4784).
    fn walk(
        &mut self,
        tree: &Tree,
        value: usize,
        parent: &str,
        parent_key: Option<&str>,
        depth: usize,
    ) {
        if depth > MAX_DEPTH {
            return;
        }
        match tree.kind(value) {
            TreeKind::Map => {
                for (key, line, child) in tree.pairs(value) {
                    if self.pairs >= MAX_PAIRS {
                        return;
                    }
                    self.pairs += 1;
                    if normalize_id(&key).is_empty() {
                        continue;
                    }
                    let nid = match parent_key.filter(|key| !key.is_empty()) {
                        Some(parent_key) => make_id([self.stem.as_str(), parent_key, key.as_str()]),
                        None => make_id([self.stem.as_str(), key.as_str()]),
                    };
                    if nid.is_empty() {
                        continue;
                    }
                    self.node(&nid, &key, line);
                    self.edge(parent, &nid, line);
                    if tree.kind(child) != TreeKind::Scalar {
                        self.walk(tree, child, &nid, Some(&key), depth + 1);
                    }
                }
            }
            TreeKind::Seq => {
                for item in tree.items(value) {
                    if tree.kind(item) != TreeKind::Scalar {
                        self.walk(tree, item, parent, parent_key, depth + 1);
                    }
                }
            }
            TreeKind::Scalar => {}
        }
    }
}

/// The folder names of a path, case-folded.
fn folded_parts(path: &Path) -> Vec<String> {
    path.components()
        .map(|c| casefold(&c.as_os_str().to_string_lossy()))
        .collect()
}

/// `path.parents[n]`, lexically.
fn ancestor(path: &Path, n: usize) -> Option<PathBuf> {
    path.ancestors().nth(n + 1).map(Path::to_path_buf)
}

/// `_github_workflow_repo_root` (Graphify 0.9.124, #5565): the repository
/// root of a file directly under `.github/workflows/`.
fn github_workflow_repo_root(path: &Path) -> Option<PathBuf> {
    let parts = folded_parts(path);
    let n = parts.len();
    (n >= 3 && parts[n - 3] == ".github" && parts[n - 2] == "workflows")
        .then(|| ancestor(path, 2))
        .flatten()
}

/// `_composite_action_repo_root`: for an `action.yml`/`action.yaml`, the
/// folder holding its nearest `.github`, else the scan root, else its own
/// folder.
fn composite_action_repo_root(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_string_lossy();
    if !["action.yml", "action.yaml"].contains(&casefold(&name).as_str()) {
        return None;
    }
    let parts = folded_parts(path);
    for index in (0..parts.len().saturating_sub(1)).rev() {
        if parts[index] == ".github" {
            return ancestor(path, parts.len() - index - 1);
        }
    }
    super::markdown::active_scan_root().or_else(|| path.parent().map(Path::to_path_buf))
}

/// A mapping node's values by key (`dict` of `_mapping_pairs`).
fn mapping(tree: &Tree, id: usize) -> HashMap<String, usize> {
    tree.pairs(id)
        .into_iter()
        .map(|(key, _, value)| (key, value))
        .collect()
}

/// A `run` default: absent (None), or present as a string or not.
type Setting = Option<Option<String>>;

fn setting(tree: &Tree, map: &HashMap<String, usize>, key: &str) -> Setting {
    map.get(key)
        .map(|&id| tree.scalar_str(id).map(str::to_string))
}

/// `_run_defaults`: `(shell, working-directory)` of `defaults.run`.
fn run_defaults(tree: &Tree, id: usize) -> (Setting, Setting) {
    if tree.kind(id) != TreeKind::Map {
        return (None, None);
    }
    let Some(&defaults) = mapping(tree, id).get("defaults") else {
        return (None, None);
    };
    if tree.kind(defaults) != TreeKind::Map {
        return (None, None);
    }
    let Some(&run) = mapping(tree, defaults).get("run") else {
        return (None, None);
    };
    if tree.kind(run) != TreeKind::Map {
        return (None, None);
    }
    let run = mapping(tree, run);
    (
        setting(tree, &run, "shell"),
        setting(tree, &run, "working-directory"),
    )
}

/// `_runs_on_defaults_to_bash`: `runs-on` names, with no expression, a
/// runner whose default shell is Bash (not Windows, not only
/// self-hosted/architecture labels).
fn runs_on_defaults_to_bash(tree: &Tree, id: usize) -> bool {
    const NON_OS: &[&str] = &["self-hosted", "x64", "x86", "arm", "arm64"];
    let label = |id: usize| -> Option<String> {
        let value = tree.scalar_str(id)?;
        let cleaned = casefold(value.trim());
        if cleaned.is_empty() || cleaned.contains('$') {
            return None;
        }
        let windows = cleaned.starts_with("windows")
            || cleaned
                .split(|c: char| c == '-' || c == '_' || c == '/' || c.is_whitespace())
                .any(|part| part == "windows");
        (!windows).then_some(cleaned)
    };
    match tree.kind(id) {
        TreeKind::Scalar => label(id).is_some_and(|l| !NON_OS.contains(&l.as_str())),
        TreeKind::Seq => {
            let items = tree.items(id);
            if items.is_empty() {
                return false;
            }
            let mut labels = vec![];
            for item in items {
                match label(item) {
                    Some(l) => labels.push(l),
                    None => return false,
                }
            }
            labels.iter().any(|l| !NON_OS.contains(&l.as_str()))
        }
        TreeKind::Map => {
            let runs = mapping(tree, id);
            if let Some(&group) = runs.get("group")
                && tree
                    .scalar_str(group)
                    .is_none_or(|g| g.is_empty() || g.contains('$'))
            {
                return false;
            }
            match runs.get("labels") {
                Some(&labels) if tree.kind(labels) != TreeKind::Map => {
                    runs_on_defaults_to_bash(tree, labels)
                }
                _ => false,
            }
        }
    }
}

/// `_is_bash_shell`: the shell runs Bash (or another POSIX shell); an
/// absent shell is the runner's default.
fn is_bash_shell(shell: &Setting, default_is_bash: bool) -> bool {
    let Some(shell) = shell else {
        return default_is_bash;
    };
    let Some(shell) = shell else {
        return false;
    };
    let cleaned = shell.trim();
    if cleaned.is_empty() || cleaned.contains('$') || cleaned.contains('\0') {
        return false;
    }
    let tokens = cleaned.split_whitespace().collect::<Vec<_>>();
    let name = |token: &str| casefold(token.rsplit('/').next().unwrap_or(token));
    let Some(&first) = tokens.first() else {
        return false;
    };
    let mut exe = name(first);
    if exe == "env" {
        exe = tokens[1..]
            .iter()
            .copied()
            .find(|t| !t.starts_with('-') && !t.contains('='))
            .map(name)
            .unwrap_or_default();
    }
    ["bash", "sh", "zsh", "ksh", "dash"].contains(&exe.as_str())
}

/// `_resolve_safe` for a workflow's own folders: `candidate` resolved, when
/// it is no UNC path and lies inside `ceiling` (or where it resolves to)
/// both before and after its links are followed. Lexical checks first: a
/// refused path is never touched.
fn resolve_within(candidate: &Path, ceiling: &[PathBuf]) -> Option<PathBuf> {
    let inside = |path: &Path| {
        let absolute = crate::detect_ignore::absolute_lexical(path);
        !fsutil::is_unc_like(path)
            && !fsutil::is_unc_like(&absolute)
            && ceiling
                .iter()
                .any(|root| fsutil::lexically_within(root, &absolute))
    };
    if !inside(candidate) {
        return None;
    }
    let resolved = fsutil::resolve_missing(candidate).ok()?;
    inside(&resolved).then_some(resolved)
}

/// `_resolve_run_dir`: a step's working directory, inside the ceiling.
fn resolve_run_dir(
    repo: &Path,
    working_directory: &Setting,
    ceiling: &[PathBuf],
) -> Option<PathBuf> {
    let candidate = match working_directory {
        None => repo.to_path_buf(),
        Some(None) => return None,
        Some(Some(wd)) => {
            let wd = wd.trim();
            if wd.is_empty() || wd.starts_with(['/', '\\']) || wd.contains('$') || wd.contains('\0')
            {
                return None;
            }
            repo.join(wd)
        }
    };
    let resolved = resolve_within(&candidate, ceiling)?;
    crate::inputs::is_dir(&resolved).then_some(resolved)
}

/// A list of steps, whether its runner's default shell is Bash, and its
/// default shell and working directory.
type StepGroup = (usize, bool, Setting, Setting);

/// The edges, raw calls and `bash_sources` of a workflow's Bash steps.
type RunEdges = (Vec<Value>, Vec<Value>, Vec<Value>);

/// `_extract_workflow_run_edges` (Graphify 0.9.124, #5565): each `run:`
/// step of a workflow job (or of a composite action) whose shell is Bash
/// is read as Bash in memory, anchored at the step's working directory
/// with GITHUB_WORKSPACE at the repository root. Every folder and every
/// path a step names stays inside the scan root (or, with none, the
/// repository) and is checked before it is looked at; nothing is run and
/// no file is written.
fn workflow_run_edges(
    path: &Path,
    tree: &Tree,
    root: usize,
    file_nid: &str,
    repo_root: &Path,
    composite: bool,
) -> RunEdges {
    let none = (vec![], vec![], vec![]);
    if tree.kind(root) != TreeKind::Map {
        return none;
    }
    let absolute_repo = crate::detect_ignore::absolute_lexical(repo_root);
    if fsutil::is_unc_like(repo_root) || fsutil::is_unc_like(&absolute_repo) {
        return none;
    }
    let scan_root = super::markdown::active_scan_root();
    let ceiling_root = match &scan_root {
        Some(root) => crate::detect_ignore::absolute_lexical(root),
        None => match fsutil::resolve_missing(&absolute_repo) {
            Ok(resolved) => resolved,
            Err(_) => return none,
        },
    };
    let mut ceiling = vec![ceiling_root.clone()];
    if let Ok(real) = fsutil::resolve_missing(&ceiling_root)
        && real != ceiling_root
    {
        ceiling.push(real);
    }
    let Some(repo) = resolve_within(&absolute_repo, &ceiling) else {
        return none;
    };
    let top = mapping(tree, root);
    let (workflow_shell, workflow_wd) = run_defaults(tree, root);
    let mut groups: Vec<StepGroup> = vec![];
    if composite {
        if let Some(&runs) = top.get("runs")
            && tree.kind(runs) == TreeKind::Map
        {
            let runs = mapping(tree, runs);
            let using = runs.get("using").and_then(|&u| tree.scalar_str(u));
            if using.is_some_and(|u| casefold(u.trim()) == "composite")
                && let Some(&steps) = runs.get("steps")
                && tree.kind(steps) == TreeKind::Seq
            {
                groups.push((steps, false, None, None));
            }
        }
    } else if let Some(&jobs) = top.get("jobs")
        && tree.kind(jobs) == TreeKind::Map
    {
        for (_, _, job) in tree.pairs(jobs) {
            if tree.kind(job) != TreeKind::Map {
                continue;
            }
            let job_map = mapping(tree, job);
            let Some(&steps) = job_map.get("steps") else {
                continue;
            };
            if tree.kind(steps) != TreeKind::Seq {
                continue;
            }
            let (job_shell, job_wd) = run_defaults(tree, job);
            let shell = if job_shell.is_none() {
                workflow_shell.clone()
            } else {
                job_shell
            };
            let wd = if job_wd.is_none() {
                workflow_wd.clone()
            } else {
                job_wd
            };
            let default_is_bash = job_map
                .get("runs-on")
                .is_some_and(|&r| runs_on_defaults_to_bash(tree, r));
            groups.push((steps, default_is_bash, shell, wd));
        }
    }
    let (mut edges, mut raw_calls, mut sources) = none;
    let mut seen_edges = HashSet::new();
    let mut seen_raw = HashSet::new();
    let text =
        |value: &Value, key: &str| python_compat::string(value.get(key).unwrap_or(&json!("")));
    for (steps, default_is_bash, group_shell, group_wd) in groups {
        for step in tree.items(steps) {
            if tree.kind(step) != TreeKind::Map {
                continue;
            }
            let step_map = mapping(tree, step);
            let Some(&run) = step_map.get("run") else {
                continue;
            };
            let Some(run_text) = tree.scalar_str(run).filter(|t| !t.trim().is_empty()) else {
                continue;
            };
            let shell = if step_map.contains_key("shell") {
                setting(tree, &step_map, "shell")
            } else {
                group_shell.clone()
            };
            if !is_bash_shell(&shell, default_is_bash) {
                continue;
            }
            let wd = if step_map.contains_key("working-directory") {
                setting(tree, &step_map, "working-directory")
            } else {
                group_wd.clone()
            };
            let Some(run_dir) = resolve_run_dir(&repo, &wd, &ceiling) else {
                continue;
            };
            // Upstream takes the `|`/`>` indicator's line plus one; the
            // parser here already marks a block scalar at its first
            // content line, and any other scalar at its own line.
            let line_offset = tree.line(run).saturating_sub(1);
            let Ok(result) = super::bash::extract_bash_source(
                run_text.as_bytes(),
                super::bash::BashSource {
                    base_dir: Some(run_dir),
                    file_nid: Some(file_nid.to_string()),
                    entry_nid: Some(file_nid.to_string()),
                    scan_root: Some(ceiling_root.clone()),
                    line_offset,
                    include_declarations: false,
                    initial_var_bases: HashMap::from([(
                        "GITHUB_WORKSPACE".to_string(),
                        repo.clone(),
                    )]),
                    gha_mode: true,
                    ..super::bash::BashSource::new(path)
                },
            ) else {
                continue;
            };
            if result.get("error").is_some() {
                continue;
            }
            for edge in result["edges"].as_array().into_iter().flatten() {
                let key = (
                    text(edge, "source"),
                    text(edge, "target"),
                    text(edge, "relation"),
                    text(edge, "source_location"),
                );
                if seen_edges.insert(key) {
                    edges.push(edge.clone());
                }
            }
            let step_sources = result["bash_sources"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if !step_sources.is_empty() {
                sources.extend(step_sources);
                for call in result["raw_calls"].as_array().into_iter().flatten() {
                    let key = (
                        text(call, "caller_nid"),
                        text(call, "callee"),
                        text(call, "source_location"),
                    );
                    if seen_raw.insert(key) {
                        raw_calls.push(call.clone());
                    }
                }
            }
        }
    }
    (edges, raw_calls, sources)
}

/// `{"nodes": [], "edges": [], key: value}`.
fn empty(key: &str, value: impl Into<Value>) -> Value {
    let mut out = json!({"nodes":[],"edges":[]});
    out[key] = value.into();
    out
}

/// `extract_yaml`: structural nodes and edges of a `.yaml`/`.yml` file.
pub fn extract_yaml(path: &Path) -> Value {
    let mut raw = Vec::new();
    let read = std::fs::File::open(path)
        .and_then(|file| file.take((YAML_MAX_BYTES + 1) as u64).read_to_end(&mut raw));
    if let Err(error) = read {
        return empty("error", io_compat::read_error(&error, path));
    }
    // The failures below are the content's: the same bytes fail the same way.
    let refused = |reason: String| crate::extract::content_failure(empty("error", reason));
    if raw.len() > YAML_MAX_BYTES {
        return refused("yaml file too large to index".into());
    }
    let text = decode_ignoring_errors(&raw);
    if let Some(c) = non_printable(&text) {
        return refused(format!(
            "unacceptable character #x{:04x}: special characters are not allowed",
            c as u32
        ));
    }
    if let Some(line) = leading_tab_line(&text) {
        return refused(format!(
            "found character '\\t' that cannot start any token (line {line})"
        ));
    }
    // PyYAML's scanner skips a byte-order mark at the very start of the stream.
    let (docs, tree) =
        match yaml_frontmatter::parse_all_with_tree(text.strip_prefix('\u{feff}').unwrap_or(&text))
        {
            Ok(parsed) => parsed,
            Err(error) => return refused(error.to_string()),
        };
    let structured_docs = docs
        .iter()
        .zip(tree.roots.iter().copied())
        .filter(|(doc, _)| structured(doc))
        .collect::<Vec<_>>();
    if structured_docs.is_empty() {
        return empty("skipped", "scalar yaml");
    }
    let str_path = fsutil::path_string(path);
    let parts = crate::path_syntax::posix_parts(&str_path);
    let name = crate::path_syntax::posix_name(&parts).to_owned();
    let config_docs = structured_docs
        .into_iter()
        .filter(|(doc, root)| {
            let top = (tree.kind(*root) == TreeKind::Map).then(|| {
                tree.pairs(*root)
                    .into_iter()
                    .map(|(key, _, _)| casefold(&key))
                    .collect()
            });
            is_config_yaml(&str_path, &name, doc, top)
        })
        .collect::<Vec<_>>();
    if config_docs.is_empty() {
        return empty("skipped", "data yaml (not a config/manifest)");
    }
    let mut walk = Walk {
        stem: file_stem(path),
        path: str_path.clone(),
        nodes: Vec::new(),
        edges: Vec::new(),
        seen: HashSet::new(),
        pairs: 0,
    };
    let file_nid = make_id([str_path.as_str()]);
    walk.node(&file_nid, &name, 1);
    // GitHub Actions `run:` steps read as Bash (Graphify 0.9.124, #5565).
    let workflow_root = github_workflow_repo_root(path);
    let action_root = if workflow_root.is_none() {
        composite_action_repo_root(path)
    } else {
        None
    };
    let composite = workflow_root.is_none();
    let gha_root = workflow_root.or(action_root);
    let mut bash_sources = vec![];
    let mut raw_calls = vec![];
    let multi = config_docs.len() > 1;
    for (index, (doc, root)) in config_docs.into_iter().enumerate() {
        if multi {
            // Each document of a stream stays distinct: a Deployment and a
            // Service in one file must not merge their metadata.
            let label = doc_label(doc, index);
            let numbered = format!("doc{index}");
            let mut doc_nid = make_id([walk.stem.as_str(), numbered.as_str(), label.as_str()]);
            if doc_nid.is_empty() {
                doc_nid = make_id([walk.stem.as_str(), numbered.as_str()]);
            }
            if doc_nid.is_empty() {
                continue;
            }
            let doc_line = tree.line(root);
            walk.node(&doc_nid, &label, doc_line);
            walk.edge(&file_nid, &doc_nid, doc_line);
            walk.walk(&tree, root, &doc_nid, Some(&label), 1);
        } else {
            walk.walk(&tree, root, &file_nid, None, 0);
        }
        if let Some(repo_root) = &gha_root {
            let (edges, calls, sources) =
                workflow_run_edges(path, &tree, root, &file_nid, repo_root, composite);
            walk.edges.extend(edges);
            bash_sources.extend(sources);
            raw_calls.extend(calls);
        }
    }
    let mut out = json!({"nodes":walk.nodes,"edges":walk.edges});
    if !bash_sources.is_empty() {
        out["bash_sources"] = bash_sources.into();
        out["raw_calls"] = raw_calls.into();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extract(name: &str, text: &str) -> Value {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        extract_yaml(&path)
    }

    fn labels(result: &Value) -> Vec<String> {
        result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|node| node["label"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn keys_become_contained_nodes() {
        let result = extract("values.yaml", "replicaCount: 2\nimage:\n  tag: latest\n");
        assert_eq!(
            labels(&result),
            ["values.yaml", "replicaCount", "image", "tag"]
        );
        let edges = result["edges"].as_array().unwrap();
        assert_eq!(edges.len(), 3);
        assert!(edges.iter().all(|edge| edge["relation"] == "contains"));
        assert!(edges[2]["source"].as_str().unwrap().ends_with("image"));
    }

    #[test]
    fn multi_document_streams_label_each_document() {
        let result = extract(
            "manifests.yaml",
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: web\n---\napiVersion: v1\nkind: Service\nmetadata:\n  name: web-svc\n",
        );
        let labels = labels(&result);
        assert!(labels.contains(&"Deployment web".to_owned()));
        assert!(labels.contains(&"Service web-svc".to_owned()));
    }

    #[test]
    fn data_scalar_and_unsafe_yaml_extract_nothing() {
        assert_eq!(
            extract("scalar.yaml", "just-a-string\n")["skipped"],
            "scalar yaml"
        );
        assert_eq!(extract("empty.yaml", "")["skipped"], "scalar yaml");
        for (name, text) in [
            ("strings.yaml", "greeting: hello\nfarewell: goodbye\n"),
            ("api.yaml", "openapi: 3.0.0\npaths:\n  /x: {}\n"),
            ("list.yaml", "- one\n- two\n"),
        ] {
            assert_eq!(
                extract(name, text)["skipped"],
                "data yaml (not a config/manifest)",
                "{name}"
            );
        }
        let unsafe_tag = extract(
            "evil.yaml",
            "danger: !!python/object/apply:os.system ['true']\n",
        );
        assert!(unsafe_tag.get("error").is_some());
        assert_eq!(unsafe_tag["nodes"], json!([]));
    }

    #[test]
    fn yaml_1_1_keys_read_as_pyyaml_reads_them() {
        // `on` is the boolean True in YAML 1.1 (a GitHub workflow's trigger key).
        let result = extract("ci.yml", "on:\n  push: {}\njobs:\n  build: {}\n");
        assert_eq!(labels(&result), ["ci.yml", "on", "push", "jobs", "build"]);
        // `1` and `"1"` are two keys; `1` and `true` are one.
        let result = extract("values.yaml", "1: a\n'1': b\ntrue: c\nx: {y: 1}\n");
        assert_eq!(labels(&result), ["values.yaml", "1", "true", "x", "y"]);
        assert_eq!(result["edges"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn non_finite_floats_load_as_pyyaml_loads_them() {
        // JSON holds no infinity, yet PyYAML loads `.inf` and `.nan`; as keys
        // they read as Python's `str()` of the float, apart from the string
        // `'inf'`, whose node they share.
        let result = extract(
            "values.yaml",
            "limits:\n  - .inf\n.inf: x\n.nan: z\n'inf': w\nnested:\n  -.Inf: y\n",
        );
        assert_eq!(
            labels(&result),
            ["values.yaml", "limits", ".inf", ".nan", "nested", "-.Inf"]
        );
        assert_eq!(result["edges"].as_array().unwrap().len(), 6);
    }

    #[test]
    fn the_pair_cap_bounds_output() {
        let body = format!(
            "root:\n{}",
            (0..2000)
                .map(|i| format!("  k{i}: {i}\n"))
                .collect::<String>()
        );
        let result = extract("values.yaml", &body);
        assert_eq!(result["nodes"].as_array().unwrap().len(), 501);
    }
}
