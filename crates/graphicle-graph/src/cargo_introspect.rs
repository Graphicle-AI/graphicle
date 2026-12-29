// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/cargo_introspect.py
//! Port of graphify/cargo_introspect.py at 20a20d30d8e7eef77675651f0199d87f913bd3e7.
//! Reads manifests only; does not execute Cargo or project build scripts.
use crate::Result;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

pub fn load_toml(path: &Path) -> Result<toml::Value> {
    // A link to another machine is refused, not followed (GHSA-g6c9-j4vm-mwq4).
    let bytes = crate::fsutil::read_local_bounded(path, 16 * 1024 * 1024)
        .map_err(|error| format!("OSError: {}: {error}", path.display()))?;
    let text =
        std::str::from_utf8(&bytes).map_err(|error| format!("UnicodeDecodeError: {error}"))?;
    crate::toml_text::parse(text)
        .map_err(|error| format!("TOMLDecodeError: {error}"))
        .map_err(crate::Error::from)
}

/// `package_name` (Graphify 0.9.96, #4699): a `Cargo.toml`'s `[package]
/// name` as Rust spells it in a path (`-` -> `_`). `None` when the manifest
/// has no package name or cannot be read or parsed: no name is no crate.
pub fn package_name(manifest: &Path) -> Option<String> {
    let data = load_toml(manifest).ok()?;
    let name = data.get("package")?.get("name")?.as_str()?;
    (!name.is_empty()).then(|| name.replace('-', "_"))
}

pub fn member_manifest_paths(root: &Path, data: &toml::Value) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    if data.get("package").is_some_and(toml::Value::is_table) {
        paths.push(root.join("Cargo.toml"));
    }
    let Some(members) = data
        .get("workspace")
        .and_then(toml::Value::as_table)
        .and_then(|workspace| workspace.get("members"))
        .and_then(toml::Value::as_array)
    else {
        return Ok(paths);
    };
    let mut seen = paths
        .iter()
        .cloned()
        .collect::<std::collections::HashSet<_>>();
    for pattern in members.iter().filter_map(toml::Value::as_str) {
        // A pattern with a root or a drive (`/x`, and on Windows `\x` or
        // `C:x`) is not relative, as pathlib's glob says: on Windows `\x`
        // names the drive's root, not a folder below the workspace.
        let anchored = Path::new(pattern).has_root()
            || matches!(
                Path::new(pattern).components().next(),
                Some(Component::Prefix(_))
            );
        if Path::new(pattern).is_absolute() || anchored {
            return Err("NotImplementedError: Non-relative patterns are unsupported".into());
        }
        if pattern.is_empty() {
            return Err("ValueError: Unacceptable pattern: ''".into());
        }
        // Expanded here rather than by `glob`, which follows a matched link
        // with `fs::metadata` (GHSA-g6c9-j4vm-mwq4).
        let mut matches = expand_member_pattern(root, pattern)?;
        matches.sort();
        for member in matches {
            let manifest = member.join("Cargo.toml");
            let inside_root = climbs(pattern)
                || crate::fsutil::resolve_missing(root).ok().is_none_or(|rr| {
                    crate::fsutil::resolve_missing(&manifest).is_ok_and(|rm| rm.starts_with(&rr))
                });
            if !seen.contains(&manifest) && inside_root && local_file(&manifest) {
                seen.insert(manifest.clone());
                paths.push(manifest);
            }
        }
    }
    Ok(paths)
}

/// Whether a `members` pattern names a folder beside the workspace itself
/// (`../shared`), which Cargo allows. Any other pattern stays inside the
/// workspace, links included.
fn climbs(pattern: &str) -> bool {
    Path::new(pattern)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
}

/// The paths a workspace `members` pattern matches below `root`, as `glob`
/// with `require_literal_separator` finds them, without following a link to
/// another machine: each wildcard part lists its folder and skips such an
/// entry, and each literal part is checked before it is used.
fn expand_member_pattern(root: &Path, pattern: &str) -> Result<Vec<PathBuf>> {
    let options = glob::MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    };
    // Both separators split, as `glob` split them on Windows; a part that
    // would leave the folder (a drive, a UNC or device spelling) matches
    // nothing; repeated `**` count once.
    let mut parts = pattern
        .split(|c| c == '/' || (cfg!(windows) && c == '\\'))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    parts.dedup_by(|a, b| *a == "**" && *b == "**");
    if parts.iter().any(|part| {
        (cfg!(windows) && part.contains(':'))
            || !Path::new(part).components().all(|c| {
                matches!(
                    c,
                    Component::Normal(_) | Component::CurDir | Component::ParentDir
                )
            })
    }) {
        return Ok(Vec::new());
    }
    let too_many = || -> crate::Error {
        format!(
            "ValueError: workspace member pattern {pattern:?} lists more than {MAX_FOLDERS_LISTED} folders"
        )
        .into()
    };
    // Each path is carried with the real folder it names (`None` when it
    // could not be resolved), so an entry below it is resolved from there
    // rather than from the workspace root again, and a real folder's
    // entries are read once for the whole pattern however many paths name
    // it (`*/*/*` beside `a -> .` names the root 2^parts times).
    let start = crate::fsutil::resolve_missing(root).ok();
    let root_real = start.clone().filter(|_| !climbs(pattern));
    let mut current: Vec<(PathBuf, Option<PathBuf>)> = vec![(root.to_path_buf(), start)];
    // Folders listed for the whole pattern, by `*` parts as well as `**`:
    // `*/*/*/...` beside `a -> .` and `b -> .` would otherwise list 2^parts.
    // Every listing counts, read from the folder or remembered.
    let listed = std::cell::Cell::new(0usize);
    let mut listings: std::collections::HashMap<PathBuf, Option<Listing>> =
        std::collections::HashMap::new();
    let mut list = |folder: &Path, real: Option<&Path>| -> Result<Option<Listing>> {
        listed.set(listed.get() + 1);
        if listed.get() > MAX_FOLDERS_LISTED {
            return Err(too_many());
        }
        let Some(real) = real else {
            return Ok(read_listing(folder, None));
        };
        Ok(listings
            .entry(real.to_path_buf())
            .or_insert_with(|| read_listing(folder, Some(real)))
            .clone())
    };
    for (index, part) in parts.iter().enumerate() {
        let last = index + 1 == parts.len();
        current.sort_by(|a, b| a.0.cmp(&b.0));
        current.dedup_by(|a, b| a.0 == b.0);
        if current.len() > MAX_FOLDERS_LISTED {
            return Err(too_many());
        }
        let wildcard = part.contains(['*', '?', '[']);
        // A wildcard part other than `**` lists each folder once: a part
        // that cannot stay within the bound fails before listing any.
        if wildcard && *part != "**" && listed.get() + current.len() > MAX_FOLDERS_LISTED {
            return Err(too_many());
        }
        let mut next = Vec::new();
        let matcher = if wildcard {
            Some(glob::Pattern::new(part).map_err(|error| format!("ValueError: {error}"))?)
        } else {
            None
        };
        for (base, base_real) in &current {
            let mut candidates: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
            if *part == "**" {
                candidates.push((base.clone(), base_real.clone()));
                // Local links are followed, as glob follows them, but each
                // real folder is entered once and the walk is bounded in
                // depth and in folders listed: `a -> .` beside `b -> .`
                // would otherwise list 2^depth folders.
                let mut entered = std::collections::HashSet::new();
                if let Some(real) = base_real {
                    entered.insert(real.clone());
                }
                // The real folders are walked before any link is entered,
                // so a link to a folder (an alias beside it, or one deep in
                // the tree) never takes the folder's own path from it; each
                // link's folders are walked before the next link's.
                let mut folders = vec![(base.clone(), base_real.clone(), 0usize)];
                let mut links = std::collections::VecDeque::new();
                loop {
                    let popped = folders.pop().or_else(|| {
                        // Every real folder is walked: the first link listed
                        // to a folder not walked yet is entered.
                        std::iter::from_fn(|| links.pop_front()).find_map(
                            |(path, real, depth): (PathBuf, PathBuf, usize)| {
                                entered
                                    .insert(real.clone())
                                    .then_some((path, Some(real), depth))
                            },
                        )
                    });
                    let Some((folder, real, depth)) = popped else {
                        break;
                    };
                    // Nothing below this depth is matched: not listed.
                    if depth >= 32 {
                        continue;
                    }
                    let Some(entries) = list(&folder, real.as_deref())? else {
                        continue;
                    };
                    for entry in entries.iter() {
                        let path = folder.join(&entry.name);
                        let (real, link) = match &entry.child {
                            Child::Remote => continue,
                            Child::Real { real, link } => (real.clone(), *link),
                            // Not resolved: a match when it is a folder, not
                            // walked.
                            Child::Unresolved => {
                                if path.is_dir() {
                                    candidates.push((path, None));
                                }
                                continue;
                            }
                        };
                        if !entry.is_dir {
                            continue;
                        }
                        if root_real.as_deref().is_some_and(|rr| !real.starts_with(rr)) {
                            continue;
                        }
                        candidates.push((path.clone(), Some(real.clone())));
                        if link {
                            links.push_back((path, real, depth + 1));
                        } else if entered.insert(real.clone()) {
                            folders.push((path, Some(real), depth + 1));
                        }
                    }
                }
            } else if let Some(matcher) = &matcher {
                let Some(entries) = list(base, base_real.as_deref())? else {
                    continue;
                };
                for entry in entries.iter() {
                    if !matcher.matches_with(&entry.name.to_string_lossy(), options) {
                        continue;
                    }
                    let real = match &entry.child {
                        Child::Remote => continue,
                        Child::Real { real, .. } => Some(real.clone()),
                        Child::Unresolved => None,
                    };
                    candidates.push((base.join(&entry.name), real));
                }
            } else {
                let path = base.join(part);
                let resolved = match base_real {
                    Some(real) => crate::fsutil::resolve_missing_from(real, Path::new(part)),
                    None => crate::fsutil::resolve_missing(&path),
                };
                match resolved {
                    Err(error) if crate::fsutil::is_refusal(&error) => {}
                    resolved => candidates.push((path, resolved.ok())),
                }
            }
            for (path, real) in candidates {
                if let (Some(rr), Some(rm)) = (root_real.as_deref(), real.as_deref())
                    && !rm.starts_with(rr)
                {
                    continue;
                }
                let target = real.as_deref().unwrap_or(&path);
                if last || target.is_dir() {
                    if last && !target.exists() {
                        continue;
                    }
                    next.push((path, real));
                    if next.len() > MAX_FOLDERS_LISTED {
                        return Err(too_many());
                    }
                }
            }
        }
        current = next;
    }
    Ok(current.into_iter().map(|(path, _)| path).collect())
}

/// A folder's entries as [`read_listing`] judged them.
type Listing = std::rc::Rc<[Listed]>;

/// One entry of a folder [`expand_member_pattern`] lists.
struct Listed {
    name: std::ffi::OsString,
    /// Whether it is a folder (through a link, the folder the link names).
    is_dir: bool,
    child: Child,
}

/// Where a listed entry leads.
enum Child {
    /// Through a link to another machine (GHSA-g6c9-j4vm-mwq4): skipped.
    Remote,
    /// The real path it names, and whether the entry itself is a link.
    Real { real: PathBuf, link: bool },
    /// A link that could not be resolved (a loop, say).
    Unresolved,
}

/// The entries of `folder`, sorted by name, each judged once: a link is
/// resolved from `real`, the real folder `folder` names (or, without one,
/// from `folder` itself), and one to another machine is marked, never
/// followed. `None` when the folder cannot be read.
fn read_listing(folder: &Path, real: Option<&Path>) -> Option<Listing> {
    let entries = std::fs::read_dir(real.unwrap_or(folder)).ok()?;
    let mut entries = entries.flatten().collect::<Vec<_>>();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    Some(
        entries
            .into_iter()
            .map(|entry| {
                let name = entry.file_name();
                let plain = entry.file_type().ok().filter(|kind| !kind.is_symlink());
                if let Some(kind) = plain {
                    let real = real.map_or_else(|| entry.path(), |real| real.join(&name));
                    return Listed {
                        name,
                        is_dir: kind.is_dir(),
                        child: Child::Real { real, link: false },
                    };
                }
                let resolved = match real {
                    Some(real) => crate::fsutil::resolve_missing_from(real, Path::new(&name)),
                    None => crate::fsutil::resolve_missing(&folder.join(&name)),
                };
                match resolved {
                    Err(error) if crate::fsutil::is_refusal(&error) => Listed {
                        name,
                        is_dir: false,
                        child: Child::Remote,
                    },
                    Err(_) => Listed {
                        name,
                        is_dir: false,
                        child: Child::Unresolved,
                    },
                    Ok(real) => Listed {
                        name,
                        is_dir: real.is_dir(),
                        child: Child::Real { real, link: true },
                    },
                }
            })
            .collect(),
    )
}

/// The most folders one workspace member pattern lists (and the most paths
/// it matches at one part).
const MAX_FOLDERS_LISTED: usize = 100_000;

/// The resolved manifest a `[workspace.dependencies]` path names, when it
/// is there: not one on another machine than the workspace's share `home`
/// (none for a local workspace), nor one through a link to another machine
/// (GHSA-g6c9-j4vm-mwq4). Its own metadata, without following it again.
fn shared_manifest(home: &Option<String>, manifest: &Path) -> Option<PathBuf> {
    if crate::fsutil::leaves_share(home.as_deref(), manifest) {
        return None;
    }
    crate::fsutil::resolve_missing(manifest)
        .ok()
        .filter(|real| std::fs::symlink_metadata(real).is_ok())
}

/// Whether `path` is a file reached without a symbolic link to another
/// machine (GHSA-g6c9-j4vm-mwq4), judged from the resolved file's own
/// metadata rather than by following the path again.
pub fn local_file(path: &Path) -> bool {
    crate::fsutil::local_metadata(path).is_ok_and(|meta| meta.is_file())
}

/// Bounded-depth search for a `Cargo.toml` below *root* (0.9.66, #3678),
/// pruning the same noise directories the AST scanner skips. Returns the
/// sorted-first candidate, mirroring `_discover_root_manifest`.
pub fn discover_root_manifest(root: &Path) -> Option<PathBuf> {
    const MAX_DISCOVERY_DEPTH: usize = 2;
    let root_real = crate::fsutil::resolve_missing(root).ok();
    let inside = |p: &Path| -> bool {
        crate::fsutil::may_follow(p)
            && root_real.as_deref().is_none_or(|rr| {
                crate::fsutil::resolve_missing(p).is_ok_and(|rm| rm.starts_with(rr))
            })
    };
    let mut found = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((current, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        let mut dirs = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            // A link to another machine is not followed (GHSA-g6c9-j4vm-mwq4).
            if crate::fsutil::entry_points_remote(&entry) || !inside(&path) {
                continue;
            }
            if path.is_dir() {
                dirs.push(path);
            } else if depth > 0
                && path.file_name().is_some_and(|n| n == "Cargo.toml")
                && local_file(&path)
            {
                // Only a file: a dangling link or another kind of entry
                // named `Cargo.toml` would sort first and then fail to load.
                found.push(path);
            }
        }
        if depth >= MAX_DISCOVERY_DEPTH {
            continue;
        }
        for dir in dirs {
            let name = dir
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            if !crate::detect_types::is_noise_dir(&name, Some(&current)) {
                stack.push((dir, depth + 1));
            }
        }
    }
    found.sort();
    found.into_iter().next()
}

pub fn introspect_cargo(root: &Path) -> Result<Value> {
    let root = root
        .canonicalize()
        .map(|root| crate::fsutil::plain(&root))
        .map_err(|error| format!("OSError: {}: {error}", root.display()))?;
    // A workspace on a share the user chose keeps its manifests there.
    let home = crate::fsutil::share_home(&root);
    let mut root_manifest = root.join("Cargo.toml");
    // #3678: discover a manifest below the scan root when none sits at it.
    if !local_file(&root_manifest)
        && let Some(discovered) = discover_root_manifest(&root)
    {
        root_manifest = discovered;
    }
    let root_data = load_toml(&root_manifest)?;
    // #3678: members resolve relative to the manifest's own directory.
    let member_root = root_manifest.parent().unwrap_or(&root).to_path_buf();
    let workspace_dependencies = root_data
        .get("workspace")
        .and_then(toml::Value::as_table)
        .and_then(|workspace| workspace.get("dependencies"))
        .and_then(toml::Value::as_table)
        .cloned()
        .unwrap_or_default();
    let manifests = member_manifest_paths(&member_root, &root_data)?;
    let mut crates = BTreeMap::new();
    for manifest in manifests {
        let data = if manifest == root_manifest {
            root_data.clone()
        } else {
            load_toml(&manifest)?
        };
        let Some(name) = data
            .get("package")
            .and_then(toml::Value::as_table)
            .and_then(|package| package.get("name"))
            .and_then(toml::Value::as_str)
        else {
            continue;
        };
        crates.insert(name.to_owned(), (format!("crate:{name}"), manifest, data));
    }
    let relative = |path: &Path| -> Result<String> {
        Ok(path
            .strip_prefix(&root)
            .map(|path| {
                path.to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/")
            })
            .map_err(|error| format!("ValueError: {error}"))?)
    };
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    for (name, (id, manifest, _)) in &crates {
        nodes.push(
            json!({"id":id,"label":name,"source_file":relative(manifest)?,"source_location":"L1"}),
        );
    }
    for (source_id, manifest, data) in crates.values() {
        let Some(dependencies) = data.get("dependencies").and_then(toml::Value::as_table) else {
            continue;
        };
        let mut names = dependencies.keys().collect::<Vec<_>>();
        names.sort();
        for name in names {
            let mut spec = &dependencies[name];
            let inherited = spec
                .as_table()
                .is_some_and(|table| table.contains_key("workspace"));
            if inherited {
                // #3734: `dep = { workspace = true }` takes its identity from
                // `[workspace.dependencies]`; only path deps can be local.
                if spec.get("workspace").and_then(toml::Value::as_bool) != Some(true) {
                    continue;
                }
                match workspace_dependencies.get(name.as_str()) {
                    Some(shared)
                        if shared.is_table()
                            && shared.get("path").is_some_and(toml::Value::is_str) =>
                    {
                        spec = shared;
                    }
                    _ => continue,
                }
            }
            let actual_name = spec
                .as_table()
                .and_then(|spec| spec.get("package"))
                .and_then(toml::Value::as_str)
                .filter(|name| !name.is_empty())
                .unwrap_or(name);
            let Some((target_id, target_manifest, _)) = crates.get(actual_name) else {
                continue;
            };
            if inherited {
                // Shared paths are relative to the workspace root; a matching
                // name alone cannot prove a registry/git dep is local.
                let shared_path = spec.get("path").and_then(toml::Value::as_str).unwrap_or("");
                let inherited_manifest = member_root.join(shared_path).join("Cargo.toml");
                // A manifest's path may name another machine; it is not
                // looked at (GHSA-g6c9-j4vm-mwq4).
                let real = |manifest: &Path| shared_manifest(&home, manifest);
                let same = real(&inherited_manifest)
                    .zip(real(target_manifest))
                    .is_some_and(|(a, b)| a == b);
                if !same {
                    continue;
                }
            }
            edges.push(
                json!({"source":source_id,"target":target_id,"relation":"crate_depends_on",
                "context":"cargo_dependency","weight":1.0,"confidence":"EXTRACTED",
                "source_file":relative(manifest)?,"source_location":"L1"}),
            );
        }
    }
    Ok(json!({"nodes":nodes,"edges":edges}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn members(patterns: &[&str]) -> toml::Value {
        toml::Value::Table(toml::map::Map::from_iter([(
            "workspace".to_string(),
            toml::Value::Table(toml::map::Map::from_iter([(
                "members".to_string(),
                toml::Value::Array(
                    patterns
                        .iter()
                        .map(|p| toml::Value::String((*p).into()))
                        .collect(),
                ),
            )])),
        )]))
    }

    fn manifest(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "[package]\nname = \"x\"\n").unwrap();
    }

    /// 0.1.21 (O14): a member pattern with a root or a drive is not
    /// relative (pathlib's glob refuses it), on every host.
    #[test]
    fn anchored_member_patterns_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert!(member_manifest_paths(dir.path(), &members(&["/crates/*"])).is_err());
        #[cfg(windows)]
        for pattern in [r"\crates\*", "C:crates", r"\\host\share\x"] {
            assert!(
                member_manifest_paths(dir.path(), &members(&[pattern])).is_err(),
                "{pattern}"
            );
        }
    }

    /// 0.1.21 (O4, out5 C6): `**` follows local links once per real
    /// folder, so two links to `.` do not multiply the walk, and repeated
    /// `**` parts match what one does.
    #[test]
    fn double_star_walks_each_real_folder_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::fsutil::resolve_missing(dir.path()).unwrap();
        manifest(&root.join("crates/x/Cargo.toml"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(".", root.join("a")).unwrap();
            std::os::unix::fs::symlink(".", root.join("b")).unwrap();
        }
        let started = std::time::Instant::now();
        let found = member_manifest_paths(&root, &members(&["**"])).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
        assert!(
            found.contains(&root.join("crates/x/Cargo.toml")),
            "{found:?}"
        );
        let once = member_manifest_paths(&root, &members(&["**/x"])).unwrap();
        let twice = member_manifest_paths(&root, &members(&["**/**/x"])).unwrap();
        assert_eq!(once, twice);
        assert!(once.contains(&root.join("crates/x/Cargo.toml")), "{once:?}");
    }

    /// 0.1.21 (O5): a dangling link named `Cargo.toml` is not taken for
    /// the discovered root manifest.
    #[cfg(unix)]
    #[test]
    fn a_dangling_manifest_link_is_not_discovered() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::fsutil::resolve_missing(dir.path()).unwrap();
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::os::unix::fs::symlink(root.join("missing.toml"), root.join("a/Cargo.toml")).unwrap();
        manifest(&root.join("b/Cargo.toml"));
        assert_eq!(
            discover_root_manifest(&root),
            Some(root.join("b/Cargo.toml"))
        );
    }

    /// 0.1.21 review (r3): `*` parts count toward the folders a pattern
    /// lists, so `*/*/...` beside two links to `.` stops instead of listing
    /// 2^parts folders; a real folder's own path wins over a link beside it;
    /// a `[workspace.dependencies]` manifest on the workspace's own share is
    /// looked at, one on another machine is not.
    #[cfg(unix)]
    #[test]
    fn wildcards_are_bounded_real_paths_win_and_shared_manifests_stay() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::fsutil::resolve_missing(dir.path()).unwrap();
        std::os::unix::fs::symlink(".", root.join("a")).unwrap();
        std::os::unix::fs::symlink(".", root.join("b")).unwrap();
        let stars = vec!["*"; 25].join("/");
        let started = std::time::Instant::now();
        let error = member_manifest_paths(&root, &members(&[stars.as_str()])).unwrap_err();
        assert!(error.to_string().contains("lists more than"), "{error}");
        assert!(started.elapsed() < std::time::Duration::from_secs(60));

        let dir = tempfile::tempdir().unwrap();
        let root = crate::fsutil::resolve_missing(dir.path()).unwrap();
        manifest(&root.join("crates/x/Cargo.toml"));
        manifest(&root.join("crates/x/inner/y/Cargo.toml"));
        std::os::unix::fs::symlink("crates/x", root.join("alias")).unwrap();
        let found = member_manifest_paths(&root, &members(&["**"])).unwrap();
        for real in ["crates/x/Cargo.toml", "crates/x/inner/y/Cargo.toml"] {
            assert!(found.contains(&root.join(real)), "{real}: {found:?}");
        }

        manifest(&root.join("crates/core/Cargo.toml"));
        let share = PathBuf::from(format!("/{}", root.display()));
        let _scan = crate::fsutil::begin_scan(&share);
        let home = crate::fsutil::share_home(&share);
        assert!(home.is_some());
        let shared = share.join("crates/core/Cargo.toml");
        assert!(shared_manifest(&home, &shared).is_some());
        assert!(shared_manifest(&None, &shared).is_none());
        assert!(shared_manifest(&home, Path::new("//another-host/share/Cargo.toml")).is_none());
    }
}
