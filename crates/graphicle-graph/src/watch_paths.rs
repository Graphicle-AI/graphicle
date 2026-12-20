// Adapted from Graphify 0.9.131 (05849b4d), Apache-2.0; see NOTICE.md.
// Upstream: graphify/__main__.py, graphify/watch.py
//! Path identities for incremental updates, including relocated graph roots.
use crate::{build, detect_ignore::absolute_lexical, extractors::resolution::resolved};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::LazyLock,
};

pub fn text(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or("").to_string()
}
pub fn items(v: &Value, key: &str) -> Vec<Value> {
    v[key].as_array().cloned().unwrap_or_default()
}
/// The array under `key`, borrowed (empty when absent or not an array): what
/// [`items`] copies, for readers that only look.
pub fn items_ref<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map_or(&[], Vec::as_slice)
}
pub fn norm(source: &str, root: Option<&Path>) -> String {
    build::norm_path(source, root)
}
static REMOTE_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[A-Za-z][A-Za-z0-9+.\-]+://?").unwrap());
pub fn remote(source: &str) -> bool {
    REMOTE_RE.is_match(source)
}
pub fn report_root_label(path: &Path) -> String {
    if path.is_absolute() {
        path.file_name()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned())
    } else if path == Path::new(".") {
        std::env::current_dir()
            .ok()
            .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()))
            .unwrap_or_default()
    } else {
        path.to_string_lossy().into_owned()
    }
}
pub fn changed_candidates(raw: &Path, change_root: &Path, watch_root: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let bases = if raw.is_absolute() {
        vec![raw.to_path_buf()]
    } else {
        vec![change_root.join(raw), watch_root.join(raw)]
    };
    // A changed path on another machine than the watched folder's share is
    // taken as spelled, not resolved (GHSA-g6c9-j4vm-mwq4).
    let home = crate::fsutil::share_home(watch_root);
    for p in bases {
        let spelled = absolute_lexical(&p);
        let real = (!crate::fsutil::leaves_share(home.as_deref(), &p)).then(|| resolved(&p));
        for p in std::iter::once(spelled).chain(real) {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}
pub fn relativize(payload: &mut Value, root: &Path, scope: Option<&Path>) {
    let home = crate::fsutil::share_home(root);
    for bucket in ["nodes", "edges", "hyperedges"] {
        if let Some(a) = payload.get_mut(bucket).and_then(Value::as_array_mut) {
            for item in a {
                for key in ["source_file", "definition_file"] {
                    let source = text(item, key);
                    let path = Path::new(&source);
                    // A path on another machine than the root's share is
                    // not resolved (GHSA-g6c9-j4vm-mwq4): it is no path
                    // under the root either.
                    if !path.is_absolute() || crate::fsutil::leaves_share(home.as_deref(), path) {
                        continue;
                    }
                    let full = resolved(path);
                    if scope.is_some_and(|s| !full.starts_with(s)) {
                        continue;
                    }
                    if let Ok(rel) = full.strip_prefix(root) {
                        item[key] = json!(rel.to_string_lossy().replace('\\', "/"));
                    }
                }
            }
        }
    }
}
pub fn rebase(payload: &mut Value, source_root: &Path, target_root: &Path) {
    if source_root == target_root {
        return;
    }
    // A converted Office document outside the scan root is spelled by the
    // file name of its sidecar (`extract_normalize::portable_spelling`), which
    // `StoredSourcePaths::identity` maps back to the sidecar: that name is no
    // path under the scan root, so it stays as it is.
    let converted = crate::extract_normalize::converted_dir(source_root, None);
    let mut sidecars: HashMap<String, bool> = HashMap::new();
    // Looked at as a scan of the folder looks: not through a link to another
    // machine, in the output folder (one a repository shipped) or in the
    // folder (GHSA-g6c9-j4vm-mwq4).
    let mut is_sidecar = |name: &str| {
        *sidecars.entry(name.to_string()).or_insert_with(|| {
            let (sidecar, here) = (converted.join(name), source_root.join(name));
            crate::fsutil::may_follow(&sidecar)
                && sidecar.is_file()
                && !(crate::fsutil::may_follow(&here) && here.exists())
        })
    };
    let mut rebase_record = |record: &mut Value| {
        for key in ["source_file", "definition_file"] {
            let source = text(record, key);
            if source.is_empty() || Path::new(&source).is_absolute() {
                continue;
            }
            // A bare file name only: `\` separates too on Windows.
            if !source.contains(['/', '\\']) && source != ".." && is_sidecar(&source) {
                continue;
            }
            if let Ok(rel) = source_root.join(source).strip_prefix(target_root) {
                record[key] = json!(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    };
    for bucket in ["nodes", "edges", "hyperedges"] {
        if let Some(a) = payload.get_mut(bucket).and_then(Value::as_array_mut) {
            for item in a {
                rebase_record(item);
                // A C++ fold's declaration sites and proof files move with
                // it (Graphify 0.9.106, dd8a3148).
                if let Some(sites) = item
                    .get_mut("metadata")
                    .and_then(|m| m.get_mut("cpp_declaration_sites"))
                    .and_then(Value::as_array_mut)
                {
                    sites.iter_mut().for_each(&mut rebase_record);
                }
                if let Some(files) = item
                    .get_mut("_cpp_reconcile_files")
                    .and_then(Value::as_array_mut)
                {
                    for file in files.iter_mut() {
                        let mut proof = json!({"source_file": file.clone()});
                        rebase_record(&mut proof);
                        *file = proof["source_file"].take();
                    }
                }
            }
        }
    }
}
pub struct StoredSourcePaths {
    pub project_root: PathBuf,
    pub watch_root: PathBuf,
    pub existing_source_root: PathBuf,
    pub legacy_watch_relative: bool,
    /// Where the scan's Office documents are converted to Markdown, as
    /// `detect` spells it (`extract_normalize::converted_dir`).
    pub converted: PathBuf,
    /// The file names of the sidecars in `converted` that this run's scan
    /// lists ([`Self::with_scan`]); `None` when the scan is not known.
    scanned_sidecars: Option<HashSet<String>>,
    /// Memo of `identity()` results: identities are pure functions of the
    /// stored source string once the roots are fixed, and a rebuild asks for
    /// the same handful of file identities once per node/edge.
    identity_cache: RefCell<HashMap<String, String>>,
    normalize_cache: RefCell<HashMap<String, String>>,
}
impl StoredSourcePaths {
    pub fn new(existing: &Value, out: &Path, project_root: &Path, watch_root: &Path) -> Self {
        let mut result = Self {
            project_root: project_root.into(),
            watch_root: watch_root.into(),
            existing_source_root: project_root.into(),
            legacy_watch_relative: false,
            converted: crate::extract_normalize::converted_dir(watch_root, None),
            scanned_sidecars: None,
            identity_cache: RefCell::new(HashMap::new()),
            normalize_cache: RefCell::new(HashMap::new()),
        };
        let mut prefix = None;
        // `.graphicle_root` and the stored paths come from the output folder,
        // which a repository can ship: they are looked at as a scan of the
        // watched folder looks (a path on another machine outside it is not;
        // GHSA-g6c9-j4vm-mwq4).
        // The project's folder when the watched one lies in it: the output
        // folder and the recorded root there are on the same share.
        let scanned = if watch_root.starts_with(project_root) {
            project_root
        } else {
            watch_root
        };
        let _scan = crate::fsutil::begin_scan(scanned);
        let marker = crate::fsutil::read_local(&out.join(".graphicle_root"))
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok());
        if let Some(s) = marker {
            let path = PathBuf::from(s.trim_start_matches('\u{feff}').trim());
            if path.is_absolute() {
                // A recorded root on another machine that the scan may not
                // look at is not taken.
                if !crate::fsutil::may_look_at(&path) {
                    return result;
                }
                let p = resolved(&path);
                result.existing_source_root = if anchors(existing, &p, 25) {
                    p
                } else {
                    [project_root.to_path_buf(), resolved(Path::new("."))]
                        .into_iter()
                        .find(|p| anchors(existing, p, 25))
                        .unwrap_or(p)
                };
            } else {
                let cwd = resolved(Path::new("."));
                if resolved(&cwd.join(&path)) == watch_root {
                    result.existing_source_root = cwd;
                    prefix = Some(crate::paths::normpath(&path.to_string_lossy()));
                }
            }
        }
        if let Some(prefix) = prefix.filter(|s| s != ".") {
            result.legacy_watch_relative =
                !["nodes", "links", "edges", "hyperedges"].iter().any(|b| {
                    items_ref(existing, b).iter().any(|item| {
                        let sf = norm(&text(item, "source_file"), None);
                        !sf.is_empty()
                            && !Path::new(&sf).is_absolute()
                            && (sf == prefix || sf.starts_with(&format!("{prefix}/")))
                    })
                });
        }
        result
    }
    /// The same paths, knowing this run's scan (`code`, the scanned files a
    /// rebuild extracts): a stored sidecar name then names the sidecar only
    /// while the scan lists it. The sidecar of a document that is gone stays
    /// in the converted folder, but it is no file of the project any more,
    /// and its nodes go as a deleted file's do.
    pub fn with_scan(mut self, code: &[PathBuf]) -> Self {
        self.scanned_sidecars = Some(
            code.iter()
                .map(|path| absolute_lexical(path))
                .filter(|path| path.parent() == Some(self.converted.as_path()))
                .filter_map(|path| Some(path.file_name()?.to_string_lossy().into_owned()))
                .collect(),
        );
        self.identity_cache.borrow_mut().clear();
        self
    }
    pub fn normalize(&self, source: &str) -> String {
        if let Some(hit) = self.normalize_cache.borrow().get(source) {
            return hit.clone();
        }
        let s = norm(source, Some(&self.project_root));
        let s = if s.is_empty() {
            s
        } else {
            crate::paths::normpath(&s)
        };
        self.normalize_cache
            .borrow_mut()
            .insert(source.to_owned(), s.clone());
        s
    }
    pub fn absolute_identity(&self, source: &str, root: &Path) -> String {
        let n = norm(source, None);
        if n.is_empty() {
            return n;
        }
        let n = crate::paths::normpath(&n);
        let p = Path::new(&n);
        absolute_lexical(&if p.is_absolute() {
            p.to_path_buf()
        } else {
            root.join(p)
        })
        .to_string_lossy()
        .replace('\\', "/")
    }
    pub fn identity(&self, source: &str) -> String {
        if let Some(hit) = self.identity_cache.borrow().get(source) {
            return hit.clone();
        }
        let id = self.identity_uncached(source);
        self.identity_cache
            .borrow_mut()
            .insert(source.to_string(), id.clone());
        id
    }
    fn identity_uncached(&self, source: &str) -> String {
        let n = norm(source, None);
        let root = if !n.is_empty() && !Path::new(&n).is_absolute() && self.legacy_watch_relative {
            &self.watch_root
        } else {
            &self.existing_source_root
        };
        // A converted Office document outside the scan root is stored by the
        // file name of its sidecar (`extract_normalize::portable_spelling`):
        // it names that sidecar, unless the root holds a file of that name or
        // the scan no longer lists the sidecar (its document is gone).
        if !n.is_empty() && !n.contains('/') && !Path::new(&n).is_absolute() {
            let sidecar = self.converted.join(&n);
            let here = root.join(&n);
            if crate::fsutil::may_follow(&sidecar)
                && sidecar.is_file()
                && !(crate::fsutil::may_follow(&here) && here.exists())
                && self
                    .scanned_sidecars
                    .as_ref()
                    .is_none_or(|names| names.contains(&n))
            {
                return self.absolute_identity(&sidecar.to_string_lossy(), root);
            }
        }
        self.absolute_identity(&n, root)
    }
    pub fn in_watch(&self, source: &str) -> bool {
        let id = self.identity(source);
        !id.is_empty() && Path::new(&id).starts_with(&self.watch_root)
    }
    pub fn evicted(&self, item: &Value, ids: &BTreeSet<String>) -> bool {
        ids.contains(&self.identity(&text(item, "source_file")))
    }
    pub fn rebase_preserved(&self, item: &mut Value) {
        self.rebase_own(item);
        // A `reverse_call` stamp carries its own call-site paths: they move
        // with the edge (Graphify 0.9.130, #5966).
        if let Some(stamp) = item.get_mut("reverse_call").filter(|s| s.is_object()) {
            self.rebase_own(stamp);
            if let Some(sites) = stamp.get_mut("also_seen").and_then(Value::as_array_mut) {
                for site in sites.iter_mut().filter(|s| s.is_object()) {
                    self.rebase_own(site);
                }
            }
        }
    }
    fn rebase_own(&self, item: &mut Value) {
        let sf = text(item, "source_file");
        let id = self.identity(&sf);
        if id.is_empty() {
            return;
        }
        let p = Path::new(&id);
        item["source_file"] = json!(if !p.starts_with(&self.watch_root) {
            self.normalize(&sf)
        } else {
            p.strip_prefix(&self.project_root)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or(id)
        });
    }
}
fn anchors(existing: &Value, root: &Path, sample: usize) -> bool {
    let mut checked = 0;
    for bucket in ["nodes", "links", "edges", "hyperedges"] {
        for item in items_ref(existing, bucket) {
            let n = norm(&text(item, "source_file"), None);
            if n.is_empty() || crate::paths::is_absolute_any_platform(Some(&n)) {
                continue;
            }
            checked += 1;
            let path = root.join(crate::paths::normpath(&n));
            if crate::fsutil::may_follow(&path) && path.exists() {
                return true;
            }
            if checked >= sample {
                return false;
            }
        }
    }
    checked == 0
}

#[cfg(test)]
mod tests {
    use super::StoredSourcePaths;
    use serde_json::json;

    /// Graphify 0.9.106 (dd8a3148),
    /// `test_scoped_watch_paths_rebase_both_forward_sites_and_include_proofs`.
    #[test]
    fn scoped_watch_paths_rebase_both_forward_sites_and_include_proofs() {
        let temp = tempfile::tempdir().unwrap();
        let mut payload = json!({"nodes": [{"source_file": "service.hpp",
            "_cpp_reconcile_files": ["forward.hpp", "service.hpp"],
            "metadata": {"cpp_declaration_sites": [
                {"source_file": "forward.hpp", "source_location": "L2"}]}}]});
        super::rebase(&mut payload, &temp.path().join("include"), temp.path());
        let node = &payload["nodes"][0];
        assert_eq!(
            node["_cpp_reconcile_files"],
            json!(["include/forward.hpp", "include/service.hpp"])
        );
        assert_eq!(
            node["metadata"]["cpp_declaration_sites"],
            json!([{"source_file": "include/forward.hpp", "source_location": "L2"}])
        );
    }

    /// 0.1.21 (O11): a shipped `.graphicle_root` naming another machine is
    /// not looked at (on Unix `//x` is the local `/x`, so a look would find
    /// the stored files there and take it as the source root).
    #[cfg(unix)]
    #[test]
    fn a_root_marker_on_another_machine_is_not_looked_at() {
        let temp = tempfile::tempdir().unwrap();
        let base = crate::fsutil::resolve_missing(temp.path()).unwrap();
        let (root, elsewhere) = (base.join("repo"), base.join("elsewhere"));
        std::fs::create_dir_all(elsewhere.join("pkg")).unwrap();
        std::fs::write(elsewhere.join("pkg/a.py"), "").unwrap();
        let out = root.join(".graphicle");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(
            out.join(".graphicle_root"),
            format!("/{}", elsewhere.display()),
        )
        .unwrap();
        let existing = json!({"nodes": [{"id": "a", "source_file": "pkg/a.py"}]});
        let paths = StoredSourcePaths::new(&existing, &out, &root, &root);
        assert!(
            !paths.existing_source_root.starts_with(&elsewhere),
            "{}",
            paths.existing_source_root.display()
        );
    }

    /// A watch of a subfolder rebases its extraction to the project: a
    /// sidecar's file name stays as it is (it is no path under the
    /// subfolder) and still names the sidecar, while the subfolder's own
    /// files take the subfolder's path.
    #[test]
    fn rebase_keeps_a_sidecar_name() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().canonicalize().unwrap();
        let src = project.join("src");
        let converted = crate::extract_normalize::converted_dir(&src, None);
        std::fs::create_dir_all(&converted).unwrap();
        let sidecar = converted.join("notes_0a1b2c3d.md");
        std::fs::write(&sidecar, "# Notes\n").unwrap();
        std::fs::write(src.join("main.py"), "x = 1\n").unwrap();
        let mut payload = json!({
            "nodes": [
                {"id": "notes", "source_file": "notes_0a1b2c3d.md"},
                {"id": "main", "source_file": "main.py"}
            ],
            "edges": [{"source": "notes", "target": "main", "source_file": "notes_0a1b2c3d.md"}]
        });
        super::rebase(&mut payload, &src, &project);
        assert_eq!(payload["nodes"][0]["source_file"], "notes_0a1b2c3d.md");
        assert_eq!(payload["nodes"][1]["source_file"], "src/main.py");
        assert_eq!(payload["edges"][0]["source_file"], "notes_0a1b2c3d.md");
        let paths = StoredSourcePaths::new(&json!({}), &project.join(".graphicle"), &project, &src);
        assert_eq!(
            paths.identity("notes_0a1b2c3d.md"),
            paths.absolute_identity(&sidecar.to_string_lossy(), &project)
        );
    }

    /// Knowing the scan, a sidecar's file name names the sidecar only while
    /// the scan lists it: the sidecar of a document that is gone names no
    /// file, as a deleted file's name does.
    #[test]
    fn a_sidecar_the_scan_no_longer_lists_names_no_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let converted = crate::extract_normalize::converted_dir(&root, None);
        std::fs::create_dir_all(&converted).unwrap();
        let sidecar = converted.join("notes_0a1b2c3d.md");
        std::fs::write(&sidecar, "# Notes\n").unwrap();
        let paths = |code: &[std::path::PathBuf]| {
            StoredSourcePaths::new(&json!({}), &root.join(".graphicle"), &root, &root)
                .with_scan(code)
        };
        let listed = paths(&[root.join("app.py"), sidecar.clone()]);
        assert_eq!(
            listed.identity("notes_0a1b2c3d.md"),
            listed.absolute_identity(&sidecar.to_string_lossy(), &root)
        );
        let gone = paths(&[root.join("app.py")]);
        let name = root.join("notes_0a1b2c3d.md");
        assert_eq!(
            gone.identity("notes_0a1b2c3d.md"),
            gone.absolute_identity(&name.to_string_lossy(), &root)
        );
        assert!(gone.in_watch("notes_0a1b2c3d.md"));
    }

    /// A stored source that is a converted sidecar's file name (an Office
    /// document converted outside the scan root) names the sidecar in this
    /// run's `converted` folder; a file of that name in the root wins.
    #[test]
    fn a_sidecar_name_is_the_sidecar_in_the_converted_folder() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let converted = crate::extract_normalize::converted_dir(&root, None);
        std::fs::create_dir_all(&converted).unwrap();
        let sidecar = converted.join("notes_0a1b2c3d.md");
        std::fs::write(&sidecar, "# Notes\n").unwrap();
        // A new value per check: identities are memoised.
        let paths = || StoredSourcePaths::new(&json!({}), &root.join(".graphicle"), &root, &root);
        let absolute =
            |path: &std::path::Path| paths().absolute_identity(&path.to_string_lossy(), &root);
        assert_eq!(paths().identity("notes_0a1b2c3d.md"), absolute(&sidecar));
        assert_eq!(
            paths().identity("other_0a1b2c3d.md"),
            absolute(&root.join("other_0a1b2c3d.md"))
        );
        std::fs::write(root.join("notes_0a1b2c3d.md"), "# Root notes\n").unwrap();
        assert_eq!(
            paths().identity("notes_0a1b2c3d.md"),
            absolute(&root.join("notes_0a1b2c3d.md"))
        );
    }

    /// 0.1.21 review (r3): a converted copy that is a link to another
    /// machine (a shipped output folder) is no sidecar and is not looked at,
    /// and a stored path on another machine is not resolved to make it
    /// relative (on Unix `//x` is the local `/x`: a look would find it).
    #[cfg(unix)]
    #[test]
    fn rebase_and_relativize_do_not_look_at_another_machine() {
        let temp = tempfile::tempdir().unwrap();
        let base = crate::fsutil::resolve_missing(temp.path()).unwrap();
        let (project, elsewhere) = (base.join("project"), base.join("elsewhere"));
        let src = project.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let name = "notes_0a1b2c3d.md";
        std::fs::write(elsewhere.join(name), "# notes\n").unwrap();
        let converted = crate::extract_normalize::converted_dir(&src, None);
        std::fs::create_dir_all(&converted).unwrap();
        std::os::unix::fs::symlink(
            format!("/{}", elsewhere.join(name).display()),
            converted.join(name),
        )
        .unwrap();
        let mut payload = json!({"nodes": [{"id": "n", "source_file": name}]});
        super::rebase(&mut payload, &src, &project);
        assert_eq!(payload["nodes"][0]["source_file"], format!("src/{name}"));

        std::fs::write(project.join("a.py"), "x = 1\n").unwrap();
        let remote = format!("/{}", project.join("a.py").display());
        let mut payload = json!({"nodes": [{"id": "a", "source_file": remote}]});
        super::relativize(&mut payload, &project, None);
        assert_eq!(payload["nodes"][0]["source_file"], remote);
    }
}
