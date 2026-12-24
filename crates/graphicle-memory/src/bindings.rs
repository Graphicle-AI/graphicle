//! Conservative bindings within an authorized source manifest. No files outside
//! that manifest are consulted, and unresolved receivers remain unresolved.
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
fn items<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn visible(scope: &str, caller: &str) -> bool {
    scope.is_empty()
        || caller == scope
        || caller
            .strip_prefix(scope)
            .is_some_and(|r| r.starts_with('.'))
}

/// Read JSONC: JSON with comments and trailing commas, quoted content
/// untouched. A run of commas before a closing bracket is one trailing comma,
/// however long it is and whatever comments stand in it.
pub(crate) fn configuration(content: &str) -> Option<Value> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    if let Ok(value) = serde_json::from_str::<Value>(content) {
        return Some(value);
    }
    let mut out = String::with_capacity(content.len());
    // Where the commas stand in `out` that nothing but white space has
    // followed yet: all of them go if a closing bracket does.
    let mut commas: Vec<usize> = Vec::new();
    let mut chars = content.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                commas.clear();
                out.push(c);
                loop {
                    let c = chars.next()?;
                    out.push(c);
                    match c {
                        '\\' => out.push(chars.next()?),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
                out.push('\n');
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                while chars.next()? != '*' || chars.peek() != Some(&'/') {}
                chars.next();
                out.push(' ');
            }
            ',' => {
                commas.push(out.len());
                out.push(c);
            }
            _ => {
                if matches!(c, '}' | ']') {
                    // Blanked, not removed: a position stays a position, and
                    // a long run costs no more than its length.
                    for &comma in &commas {
                        out.replace_range(comma..=comma, " ");
                    }
                }
                if !c.is_whitespace() {
                    commas.clear();
                }
                out.push(c);
            }
        }
    }
    serde_json::from_str(&out).ok()
}

fn join(parent: &str, child: &str) -> Option<String> {
    crate::structure::normalize(&Path::new(parent).join(child).to_string_lossy())
}
fn parent(path: &str) -> &str {
    Path::new(path)
        .parent()
        .and_then(Path::to_str)
        .unwrap_or("")
}

pub(crate) fn javascript_targets(base: &str, paths: &BTreeSet<String>) -> BTreeSet<String> {
    if paths.contains(base) {
        return BTreeSet::from([base.to_string()]);
    }
    let mut roots = vec![base.to_string()];
    for suffix in [".js", ".jsx", ".mjs", ".cjs"] {
        if let Some(root) = base.strip_suffix(suffix) {
            roots.push(root.to_string());
        }
    }
    let mut targets = BTreeSet::new();
    for root in roots {
        for suffix in ["ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs"] {
            for path in [format!("{root}.{suffix}"), format!("{root}/index.{suffix}")] {
                if paths.contains(&path) {
                    targets.insert(path);
                }
            }
        }
    }
    targets
}

#[derive(Default)]
struct Paths {
    base: Option<String>,
    entries: BTreeMap<String, Vec<String>>,
}
fn load_paths(
    path: &str,
    analyses: &serde_json::Map<String, Value>,
    visiting: &mut BTreeSet<String>,
) -> Option<Paths> {
    if visiting.len() >= 8 || !visiting.insert(path.to_string()) {
        return None;
    }
    let config = analyses.get(path)?.get("module_configuration")?;
    let mut result = Paths::default();
    if let Some(extends) = config["extends"].as_str() {
        // Package-based tsconfig inheritance requires a package resolver.
        if !extends.starts_with('.') {
            return None;
        }
        let mut base = join(parent(path), extends)?;
        if !base.ends_with(".json") {
            base.push_str(".json");
        }
        result = load_paths(&base, analyses, visiting)?;
    }
    if let Some(base) = config["compilerOptions"]["baseUrl"].as_str() {
        result.base = Some(join(parent(path), base)?);
    }
    if let Some(entries) = config["compilerOptions"]["paths"].as_object() {
        if entries.len() > 128 {
            return None;
        }
        result.entries.clear();
        for (pattern, values) in entries {
            if pattern.matches('*').count() > 1 {
                continue;
            }
            let values: Vec<_> = values
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .take(16)
                .filter_map(|value| join(result.base.as_deref().unwrap_or(parent(path)), value))
                .collect();
            result.entries.insert(pattern.clone(), values);
        }
    }
    visiting.remove(path);
    Some(result)
}

pub(crate) fn configured_targets(
    source: &str,
    module: &str,
    analyses: &serde_json::Map<String, Value>,
    paths: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut configs: Vec<_> = paths
        .iter()
        .filter(|path| {
            matches!(
                Path::new(path).file_name().and_then(|s| s.to_str()),
                Some("tsconfig.json" | "jsconfig.json")
            ) && (parent(path).is_empty() || source.starts_with(&format!("{}/", parent(path))))
        })
        .collect();
    configs.sort_by_key(|path| {
        (
            std::cmp::Reverse(parent(path).len()),
            Path::new(path).file_name().and_then(|s| s.to_str()) != Some("tsconfig.json"),
        )
    });
    let Some(config) = configs
        .first()
        .and_then(|p| load_paths(p, analyses, &mut BTreeSet::new()))
    else {
        return BTreeSet::new();
    };
    let mut matches = Vec::new();
    for (pattern, bases) in &config.entries {
        let matched = if let Some((prefix, suffix)) = pattern.split_once('*') {
            module
                .strip_prefix(prefix)
                .and_then(|s| s.strip_suffix(suffix))
                .map(|middle| (middle, prefix.len(), suffix.len()))
        } else if pattern == module {
            Some(("", usize::MAX, usize::MAX))
        } else {
            None
        };
        if let Some((middle, prefix, suffix)) = matched {
            matches.push(((prefix, suffix), middle, bases));
        }
    }
    matches.sort_by_key(|v| std::cmp::Reverse(v.0));
    if let Some((_, middle, bases)) = matches.first() {
        // Configured fallback targets are ordered, just as in TypeScript.
        for base in *bases {
            let Some(expanded) = crate::structure::normalize(&base.replace('*', middle)) else {
                continue;
            };
            let targets = javascript_targets(&expanded, paths);
            if !targets.is_empty() {
                return targets;
            }
        }
        return BTreeSet::new();
    }
    config
        .base
        .and_then(|base| join(&base, module))
        .map(|base| javascript_targets(&base, paths))
        .unwrap_or_default()
}

fn has_js_config(source: &str, paths: &BTreeSet<String>) -> bool {
    paths.iter().any(|path| {
        matches!(
            Path::new(path).file_name().and_then(|s| s.to_str()),
            Some("tsconfig.json" | "jsconfig.json")
        ) && (parent(path).is_empty() || source.starts_with(&format!("{}/", parent(path))))
    })
}

/// Nearest ancestor directory of `source` (walking up to the manifest root)
/// holding a `package.json` or `pnpm-workspace.yaml`, mirroring Graphify's
/// `_find_js_project_anchor`. Falls back to the importer's own directory.
fn js_project_anchor(source: &str, paths: &BTreeSet<String>) -> String {
    let start = parent(source).to_string();
    let mut current = start.clone();
    loop {
        for marker in ["package.json", "pnpm-workspace.yaml"] {
            let candidate = if current.is_empty() {
                marker.to_string()
            } else {
                format!("{current}/{marker}")
            };
            if paths.contains(&candidate) {
                return current;
            }
        }
        if current.is_empty() {
            break;
        }
        current = parent(&current).to_string();
    }
    start
}

/// Unmapped `@/` project-root convention fallback (Graphify #3357). Active only
/// when no `tsconfig.json`/`jsconfig.json` governs `source`: `@/x` resolves to
/// `<anchor>/src/x` when the anchor has a `src/` directory, else `<anchor>/x`.
pub(crate) fn convention_alias_targets(
    source: &str,
    module: &str,
    paths: &BTreeSet<String>,
) -> BTreeSet<String> {
    let Some(subpath) = module.strip_prefix("@/") else {
        return BTreeSet::new();
    };
    if subpath.is_empty() || has_js_config(source, paths) {
        return BTreeSet::new();
    }
    let anchor = js_project_anchor(source, paths);
    let under = |dir: &str| {
        if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        }
    };
    let src = format!("{}src", under(&anchor));
    if paths
        .iter()
        .any(|path| path.starts_with(&format!("{src}/")))
        && let Some(base) = join(&src, subpath)
    {
        let targets = javascript_targets(&base, paths);
        if !targets.is_empty() {
            return targets;
        }
    }
    join(&anchor, subpath)
        .map(|base| javascript_targets(&base, paths))
        .unwrap_or_default()
}

/// The declared and the shadowed names of one analysis, by name: a file's
/// calls are looked up against all of them.
struct Names<'a> {
    /// The full names of the declarations, by their full and their last name.
    declared: HashMap<&'a str, Vec<&'a str>>,
    /// The scopes in which a name is shadowed.
    shadowed: HashMap<&'a str, Vec<&'a str>>,
}

impl<'a> Names<'a> {
    fn of(analysis: &'a Value) -> Self {
        let mut declared: HashMap<&str, Vec<&str>> = HashMap::new();
        for symbol in items(analysis, "symbols") {
            let full = s(symbol, "name");
            declared.entry(full).or_default().push(full);
            if let Some((_, local)) = full.rsplit_once('.') {
                declared.entry(local).or_default().push(full);
            }
        }
        let mut shadowed: HashMap<&str, Vec<&str>> = HashMap::new();
        for binding in items(analysis, "shadowed_bindings") {
            let scopes = shadowed.entry(s(binding, "name")).or_default();
            let scope = s(binding, "scope");
            if scopes.last() != Some(&scope) {
                scopes.push(scope);
            }
        }
        Self { declared, shadowed }
    }

    fn shadows(&self, name: &str, caller: &str) -> bool {
        self.shadowed
            .get(name)
            .is_some_and(|scopes| scopes.iter().any(|scope| visible(scope, caller)))
    }

    fn declaration(&self, name: &str, caller: &str) -> Option<String> {
        innermost(
            self.declared.get(name).into_iter().flatten().copied(),
            name,
            caller,
        )
    }
}

/// The one declaration of `declared` (full names) that `name` means in
/// `caller`: the innermost visible one, unless two stand equally deep.
fn innermost<'a>(
    declared: impl Iterator<Item = &'a str>,
    name: &str,
    caller: &str,
) -> Option<String> {
    let depth = |full: &str| full.matches('.').count();
    let mut found: Option<(usize, &str)> = None;
    let mut tied = false;
    for full in declared {
        let (scope, local) = full.rsplit_once('.').unwrap_or(("", full));
        if full != name && (local != name || !visible(scope, caller)) {
            continue;
        }
        match found {
            Some((deepest, _)) if depth(full) < deepest => {}
            Some((deepest, _)) if depth(full) == deepest => tied = true,
            _ => {
                found = Some((depth(full), full));
                tied = false;
            }
        }
    }
    found.filter(|_| !tied).map(|(_, full)| full.to_string())
}

fn declaration(analysis: &Value, name: &str, caller: &str) -> Option<String> {
    let declared = items(analysis, "symbols").iter().map(|v| s(v, "name"));
    innermost(declared, name, caller)
}

/// `from pkg import name` binds the submodule `pkg.name` only when the package
/// `__init__` leaves `name` unbound (importlib's `_handle_fromlist` imports the
/// submodule only for a missing attribute). That needs a complete `__init__`
/// analysis with no other top-level binding of `name`; `from . import name`
/// binds that same submodule.
pub(crate) fn leaves_submodule(init: &Value, name: &str) -> bool {
    if init["complete"] != true
        || declaration(init, name, "").is_some()
        || items(init, "shadowed_bindings")
            .iter()
            .any(|v| s(v, "scope").is_empty() && s(v, "name") == name)
    {
        return false;
    }
    items(init, "imports")
        .iter()
        .filter(|import| s(import, "scope").is_empty())
        .all(|import| {
            if items(import, "names").is_empty() {
                // `import a.b` binds `a`; `import a.b as c` binds `c`.
                let alias = s(import, "alias");
                let bound = if alias.is_empty() {
                    s(import, "module").split('.').next().unwrap_or("")
                } else {
                    alias
                };
                return bound != name;
            }
            match import["bindings"].get(name).and_then(Value::as_str) {
                None => true,
                Some(original) => {
                    import["level"] == 1 && s(import, "module").is_empty() && original == name
                }
            }
        })
}

/// Follow explicit named exports only. An incomplete/cyclic traversal cannot be
/// mistaken for a unique target, even if a different branch found a candidate.
fn exported(
    path: &str,
    name: &str,
    analyses: &serde_json::Map<String, Value>,
    names: &HashMap<&str, Names<'_>>,
    edges: &HashMap<&str, Vec<&Value>>,
    visiting: &mut BTreeSet<(String, String)>,
    remaining: &mut usize,
) -> Option<BTreeSet<(String, String)>> {
    let key = (path.to_string(), name.to_string());
    if *remaining == 0 || visiting.len() >= 16 || !visiting.insert(key.clone()) {
        return None;
    }
    *remaining -= 1;
    let analysis = analyses.get(path)?;
    let known = names.get(path)?;
    // Only what is shadowed at the top of the file hides an export.
    if known.shadows(name, "") {
        return None;
    }
    let mut found = BTreeSet::new();
    if let Some(local) = known.declaration(name, "") {
        found.insert((path.to_string(), local));
    }
    for import in items(analysis, "imports") {
        if !s(import, "scope").is_empty()
            || import["type_only"] == true
            || (!path.ends_with(".py") && import["reexport"] != true)
        {
            continue;
        }
        let Some(original) = import["bindings"].get(name).and_then(Value::as_str) else {
            continue;
        };
        // A submodule edge binds a module object, never a symbol named `name`.
        for edge in edges.get(path).into_iter().flatten().filter(|v| {
            v["line"] == import["line"]
                && s(v, "module") == s(import, "module")
                && v["kind"] == "imports"
                && s(v, "submodule").is_empty()
        }) {
            found.extend(exported(
                s(edge, "target"),
                original,
                analyses,
                names,
                edges,
                visiting,
                remaining,
            )?);
        }
    }
    visiting.remove(&key);
    Some(found)
}

/// Resolve explicit imported callable names. Unknown object receiver types,
/// wildcard imports and shadowed identifiers never become guessed call edges.
pub(crate) fn resolve_calls(
    analyses: &serde_json::Map<String, Value>,
    edges: &[Value],
) -> (Vec<Value>, Vec<Value>) {
    let mut resolved = Vec::new();
    let mut unresolved = Vec::new();
    let names: HashMap<&str, Names<'_>> = analyses
        .iter()
        .map(|(path, analysis)| (path.as_str(), Names::of(analysis)))
        .collect();
    let mut from: HashMap<&str, Vec<&Value>> = HashMap::new();
    for edge in edges {
        from.entry(s(edge, "source")).or_default().push(edge);
    }
    for (path, analysis) in analyses {
        let known = &names[path.as_str()];
        for call in items(analysis, "calls") {
            let name = s(call, "callee");
            let caller = s(call, "caller");
            let head = name.split(['.', ':']).next().unwrap_or(name);
            if known.shadows(head, caller) {
                unresolved.push(json!({"path":path,"caller":caller,"callee":name,"line":call["line"],"reason":"shadowed_or_dynamic_binding"}));
                continue;
            }
            let mut candidates = BTreeSet::new();
            let mut incomplete_export = false;
            if let Some(local) = known.declaration(name, caller) {
                candidates.insert((path.clone(), local));
            }
            if candidates.is_empty() {
                for import in items(analysis, "imports") {
                    if !visible(s(import, "scope"), caller)
                        || import["reexport"] == true
                        || import["type_only"] == true
                    {
                        continue;
                    }
                    let targets: Vec<_> = from
                        .get(path.as_str())
                        .into_iter()
                        .flatten()
                        .filter(|edge| {
                            edge["line"] == import["line"]
                                && s(edge, "module") == s(import, "module")
                                && edge["kind"] == "imports"
                        })
                        .map(|edge| (s(edge, "target"), s(edge, "submodule")))
                        .collect();
                    for (target, submodule) in targets {
                        let imported = if !submodule.is_empty() {
                            // `from pkg import sub` binds the submodule object, so
                            // `sub.fn()` (or an alias's) names `fn` inside it.
                            import["bindings"].as_object().and_then(|bindings| {
                                bindings.iter().find_map(|(local, original)| {
                                    (original.as_str() == Some(submodule))
                                        .then(|| name.strip_prefix(&format!("{local}.")))
                                        .flatten()
                                        .map(str::to_string)
                                })
                            })
                        } else {
                            import["bindings"]
                                .get(name)
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .or_else(|| {
                                    let namespace = if !s(import, "namespace").is_empty() {
                                        s(import, "namespace")
                                    } else if path.ends_with(".py")
                                        && items(import, "names").is_empty()
                                    {
                                        if !s(import, "alias").is_empty() {
                                            s(import, "alias")
                                        } else {
                                            s(import, "module")
                                        }
                                    } else {
                                        ""
                                    };
                                    if namespace.is_empty() {
                                        return None;
                                    }
                                    name.strip_prefix(&format!("{namespace}."))
                                        .or_else(|| name.strip_prefix(&format!("{namespace}::")))
                                        .map(str::to_string)
                                })
                        };
                        if let Some(imported) = imported {
                            if imported.contains('.') || imported.contains("::") {
                                continue;
                            }
                            match exported(
                                target,
                                &imported,
                                analyses,
                                &names,
                                &from,
                                &mut BTreeSet::new(),
                                &mut 256,
                            ) {
                                Some(found) => candidates.extend(found),
                                None => incomplete_export = true,
                            }
                        }
                    }
                }
            }
            if candidates.len() == 1 && !incomplete_export {
                let (target, callee) = candidates.into_iter().next().unwrap();
                resolved.push(json!({"path":path,"caller":caller,"callee_path":target,"callee":callee,"line":call["line"],
                    "basis":if target==*path{"unique_visible_declaration_candidate"}else{"explicit_import_binding"},"runtime_verified":false}));
            } else {
                unresolved.push(json!({"path":path,"caller":caller,"callee":name,"line":call["line"],"reason":if incomplete_export {"incomplete_or_cyclic_export"} else if candidates.is_empty(){"external_or_dynamic_call"}else{"ambiguous_call_binding"}}));
            }
        }
    }
    (resolved, unresolved)
}
