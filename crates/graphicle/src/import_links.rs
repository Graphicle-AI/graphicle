//! Linking the imports between the projects of a workspace.
//!
//! Each project is indexed on its own; this pass resolves the imports of one
//! project against what the others export (`gf_cross_edges`,
//! `gf_cross_unresolved`). It is made for a workspace of many projects:
//!
//! * One project's graph is in memory at a time. The pass reads it, keeps the
//!   project's small export index, stores that, and drops the graph.
//! * Graphs are read and imports resolved on read-only snapshots. What a
//!   project's link found is written in a transaction of its own, so the
//!   store's write lock is free between projects.
//! * Each write first checks that the caller still holds the work (a `link`
//!   job checks and renews its lease) and that the workspace is still as the
//!   pass read it: the same projects, at the same episodes, with the same
//!   projects nested in them. What no longer is, is not written, and the same
//!   transaction queues the `link` job that reads it again. So two passes may
//!   overlap (`graph.link` runs beside a `link` job). A pass that is stopped
//!   leaves every project it finished linked, and the next pass starts from
//!   there.
//! * A project is linked again only when its own files changed, or when what
//!   it can see of the packages it imports changed ([`Surface::seen`]).
//!
//! [`link_full`] rebuilds and relinks everything. Both leave the same rows.
use crate::db::{Connection, params};
use crate::graph_projection::{
    blob, episode_heads, linkable_episode, manifests, passing, pr_scratch_projects, repo_readable,
};
use crate::jobs::{self, Job};
use crate::store::{Principal, Store, authorize_hash, one, rows, s};
use crate::{Result, digest, now};
use graphicle::graph::{Graph, Node};
use graphicle_memory::graph::cross_repo_imports::{
    self as xrepo, Ecosystem, ExportIndex, PackageIdentity, PackageManifest,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::OnceLock;

/// Version of the stored link state (`gf_cross_link_state`). Another value,
/// as after an upgrade, rebuilds every export index and relinks every
/// project once.
pub const LINK_STATE_FORMAT: &str = concat!("xrepo-link-2/", env!("CARGO_PKG_VERSION"));

/// Why a workspace with fewer than two linkable projects is skipped.
const FEWER_THAN_TWO: &str = "fewer_than_two_repositories";
/// Most files a pass names of those whose imports it could not read.
const MAX_FAILED_FILES: usize = 20;

// ---------------------------------------------------------------------------
// What a project exports, and what another project can see of it

/// Whether `module` is `root` or lies below it, in `ecosystem`'s spelling.
fn owns(ecosystem: Ecosystem, root: &str, module: &str) -> bool {
    let separator = match ecosystem {
        Ecosystem::Python => '.',
        Ecosystem::Node | Ecosystem::Go => '/',
    };
    module
        .strip_prefix(root)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(separator))
}

/// A project's export index in short: its packages, and a digest of the
/// names below each import root. The digests are of the index itself, never
/// of the graph it was built from, so a change that alters the exported names
/// alters them whether or not it altered a node of the graph.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Surface {
    /// Folders of nested projects whose packages and modules are left out.
    nested: Vec<String>,
    packages: Vec<PackageIdentity>,
    /// Digest of the modules and symbols below each import root
    /// ([`root_key`]).
    names: BTreeMap<String, String>,
    /// Digest of whatever no import root covers. Every project then depends
    /// on it: nothing in the index is ever left out of the comparison.
    rest: Option<String>,
    modules: usize,
    /// Each package's import roots as [`Mentions::reach`] looks for them:
    /// every project of the workspace is compared with every other.
    #[serde(skip)]
    spelled: OnceLock<Vec<Vec<Spelled>>>,
}

/// An import root in the spelling of [`plain`], and what modules below it
/// begin with; also its package part, where that is another one.
#[derive(Clone, Debug)]
struct Spelled(Vec<(String, String)>);

impl Spelled {
    fn of(root: &str) -> Self {
        let mut spellings = vec![plain(root)];
        let package = plain(package_part(root));
        if package != spellings[0] {
            spellings.push(package);
        }
        Self(
            spellings
                .into_iter()
                .map(|root| {
                    let below = format!("{root}_");
                    (root, below)
                })
                .collect(),
        )
    }
}

fn root_key(ecosystem: Ecosystem, root: &str) -> String {
    format!("{}:{root}", ecosystem.as_str())
}

impl Surface {
    /// The surface of `index`, from which the folders in `nested` are
    /// already left out ([`leave_out`]).
    fn of(index: &mut ExportIndex, nested: &[String]) -> Self {
        let packages = std::mem::take(&mut index.packages);
        let modules = std::mem::take(&mut index.modules);
        let repo = std::mem::take(&mut index.repo);
        let episode = index.episode.take();
        // What the index holds beside its packages and modules.
        let other = json!(*index);
        let other = (other != json!(ExportIndex::default())).then_some(other);

        let mut owned: BTreeMap<(Ecosystem, &str), Vec<String>> = packages
            .iter()
            .flat_map(|package| {
                package
                    .import_roots
                    .iter()
                    .map(|root| ((package.ecosystem, root.as_str()), Vec::new()))
            })
            .collect();
        let mut loose = Vec::new();
        for (path, module) in &modules {
            let entry = digest(&json!([path, module]));
            let mut claimed = false;
            for ((ecosystem, root), names) in &mut owned {
                if owns(*ecosystem, root, path) {
                    names.push(entry.clone());
                    claimed = true;
                }
            }
            if !claimed {
                loose.push(entry);
            }
        }
        let names = owned
            .iter()
            .map(|((ecosystem, root), names)| (root_key(*ecosystem, root), digest(&json!(names))))
            .collect();
        let rest = (other.is_some() || !loose.is_empty()).then(|| digest(&json!([other, loose])));
        let surface = Self {
            nested: nested.to_vec(),
            packages: packages.clone(),
            names,
            rest,
            modules: modules.len(),
            spelled: OnceLock::new(),
        };
        index.packages = packages;
        index.modules = modules;
        index.repo = repo;
        index.episode = episode;
        surface
    }

    fn is_empty(&self) -> bool {
        self.packages.is_empty() && self.modules == 0
    }

    fn roots(&self) -> Vec<(Ecosystem, String)> {
        self.packages
            .iter()
            .flat_map(|package| {
                package
                    .import_roots
                    .iter()
                    .map(|root| (package.ecosystem, root.clone()))
            })
            .collect()
    }

    /// Digest of what a project with these `mentions` can see here: the
    /// packages it may import, in the index's order, with every name below
    /// their mentioned roots. `None` when it imports nothing from here.
    fn seen(&self, mentions: &Mentions) -> Option<String> {
        let spelled = self.spelled.get_or_init(|| {
            self.packages
                .iter()
                .map(|package| {
                    package
                        .import_roots
                        .iter()
                        .map(|root| Spelled::of(root))
                        .collect()
                })
                .collect()
        });
        let packages: Vec<Value> = self
            .packages
            .iter()
            .zip(spelled)
            .filter_map(|(package, spelled)| {
                let names: Vec<Value> = package
                    .import_roots
                    .iter()
                    .zip(spelled)
                    .filter(|(_, spelled)| mentions.reach(spelled))
                    .map(|(root, _)| {
                        json!([root, self.names.get(&root_key(package.ecosystem, root))])
                    })
                    .collect();
                (!names.is_empty()).then(|| json!([package, names]))
            })
            .collect();
        if packages.is_empty() && self.rest.is_none() {
            return None;
        }
        Some(digest(&json!([packages, self.rest])))
    }
}

/// The external modules a project's graph imports, in the plain spelling both
/// a module path and the graph's stub node for it reduce to ([`plain`]). It
/// says which import roots the project may import from. It may name one too
/// many (`core` for an import of `core_utils`), which costs a relink, and
/// never one too few, which would keep an outdated link.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Mentions {
    /// The project depends on every other: a link found a project the names
    /// did not, so they cannot be trusted for it.
    all: bool,
    names: BTreeSet<String>,
}

/// `text` with every character but ASCII letters and digits as `_`, without
/// leading `_`. The stub node of module `a.b` is `a_b`, of a Go package
/// `go_pkg_…` and of a Node package `ref_…`, each a prefix-preserving
/// spelling of the module path.
fn plain(text: &str) -> String {
    let spelled: String = text
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    spelled.trim_start_matches('_').to_string()
}

/// The package part of a Node module path: `@scope/name` or its first segment.
fn package_part(path: &str) -> &str {
    let from = if path.starts_with('@') {
        path.find('/').map_or(path.len(), |at| at + 1)
    } else {
        0
    };
    path[from..].find('/').map_or(path, |at| &path[..from + at])
}

/// Whether the graph holds `node` as a stub for something outside the project.
fn external(node: &Node) -> bool {
    let text = |key: &str| node.attributes.get(key).and_then(Value::as_str);
    node.attributes.get("external") == Some(&Value::Bool(true))
        || text("type") == Some("external")
        || (text("file_type") == Some("concept")
            && node.id.as_str().is_some_and(|id| id.starts_with("ref_")))
}

impl Mentions {
    fn of(graph: &Graph) -> Self {
        let nodes = graph.nodes();
        let targets: BTreeSet<usize> = graph
            .iter_edges()
            .map(|(_, target, _)| target)
            .filter(|&target| external(&nodes[target]))
            .collect();
        let mut names = BTreeSet::new();
        for target in targets {
            let node = &nodes[target];
            let id = node
                .id
                .as_str()
                .map_or_else(|| node.id.to_string(), str::to_string);
            let id = plain(&id);
            for prefix in ["go_pkg_", "ref_"] {
                if let Some(module) = id.strip_prefix(prefix) {
                    names.insert(plain(module));
                }
            }
            names.insert(id);
            if let Some(label) = node.attributes.get("label").and_then(Value::as_str) {
                names.insert(plain(label));
            }
        }
        names.remove("");
        Self { all: false, names }
    }

    /// Whether an import may reach a module at or below `root`.
    fn reach(&self, root: &Spelled) -> bool {
        self.all
            || root.0.iter().any(|(root, below)| {
                root.is_empty()
                    || self.names.contains(root)
                    || self
                        .names
                        .range(below.clone()..)
                        .next()
                        .is_some_and(|name| name.starts_with(below))
            })
    }
}

// ---------------------------------------------------------------------------
// The projects taking part

/// Whether the repository-relative `path` is `prefix` or lies under it.
fn below(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Leave the packages and modules of nested projects out of `index`: a
/// project synced from a folder inside another project's folder owns what is
/// under it, so the outer project stops exporting it and the two never export
/// the same import root (which made every import of it ambiguous).
fn leave_out(index: &mut ExportIndex, nested: &[String]) {
    if nested.is_empty() {
        return;
    }
    index
        .packages
        .retain(|package| !nested.iter().any(|prefix| below(&package.root, prefix)));
    index
        .modules
        .retain(|_, module| !nested.iter().any(|prefix| below(&module.relpath, prefix)));
}

/// For each project of `ids`, the current folders of the others that lie
/// inside its own current folder, relative to it (`sub/dir`): the
/// nested-project rule. A project's current folder is the one it was last
/// synced from ([`crate::folders::current_folder`]); its older aliases (a
/// moved folder's old path, or a folder whose content a later `--project`
/// sync of another folder replaced) do not describe its files and take no
/// part, nor do projects without recorded folders (synced by an earlier
/// build, or over HTTP).
fn nested_folders(db: &Connection, ids: &[&str]) -> Result<HashMap<String, Vec<String>>> {
    let mut folders: Vec<(&str, PathBuf)> = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(folder) = crate::folders::current_folder(db, id)? {
            folders.push((id, folder));
        }
    }
    let mut nested: HashMap<String, Vec<String>> = HashMap::new();
    for (outer, outer_folder) in &folders {
        for (inner, inner_folder) in &folders {
            if outer == inner {
                continue;
            }
            if let Ok(relative) = inner_folder.strip_prefix(outer_folder)
                && !relative.as_os_str().is_empty()
            {
                nested
                    .entry(outer.to_string())
                    .or_default()
                    .push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    Ok(nested)
}

/// A project that can take part, at the episode this pass links.
#[derive(Clone, Debug)]
struct Project {
    id: String,
    name: String,
    episode: String,
    /// Whether `episode` is the current head set.
    current: bool,
    /// Folders of the projects nested in this one.
    nested: Vec<String>,
}

/// What one snapshot of the store says about the workspace.
struct View {
    projects: Vec<Project>,
    /// Projects the principal may not read.
    hidden: usize,
    /// Projects without a recorded episode.
    unprojected: Vec<String>,
    scratch: BTreeSet<String>,
    readings: Readings,
}

fn view(db: &Connection, workspace: &str, p: &Principal) -> Result<View> {
    let mut hidden = 0;
    let mut unprojected = Vec::new();
    let mut projects = Vec::new();
    for row in rows(
        db,
        "SELECT id,name FROM repo_projects WHERE workspace_id=? ORDER BY created_at,id",
        [workspace],
    )? {
        let id = s(&row, "id").to_string();
        if !repo_readable(db, p, &id)? {
            hidden += 1;
            continue;
        }
        let Some((episode, current)) = linkable_episode(db, &id)? else {
            unprojected.push(id);
            continue;
        };
        projects.push(Project {
            id,
            name: s(&row, "name").to_string(),
            episode,
            current,
            nested: Vec::new(),
        });
    }
    let ids: Vec<&str> = projects.iter().map(|project| project.id.as_str()).collect();
    let mut nested = nested_folders(db, &ids)?;
    for project in &mut projects {
        project.nested = nested.remove(&project.id).unwrap_or_default();
    }
    let read = projects
        .iter()
        .map(|project| {
            let nested = project.nested.iter().cloned().collect();
            (project.id.clone(), (project.episode.clone(), nested))
        })
        .collect();
    Ok(View {
        projects,
        hidden,
        unprojected,
        scratch: pr_scratch_projects(db, workspace)?,
        readings: Readings {
            read,
            seen: marks(db, workspace)?,
            moved: BTreeSet::new(),
            refolded: BTreeSet::new(),
            added: BTreeSet::new(),
            followed_by: Value::Null,
        },
    })
}

/// A project's sync generation, its latest recorded episode, and when its
/// folder was last recorded. While they hold, its reading holds too.
type Mark = (i64, i64, String);

fn marks(db: &Connection, workspace: &str) -> Result<HashMap<String, Mark>> {
    Ok(rows(
        db,
        "SELECT r.id,r.generation,(SELECT coalesce(max(e.sequence),0) FROM gf_episodes e WHERE e.repository_id=r.id) AS sequence,\
         (SELECT max(f.updated_at) FROM repo_folders f WHERE f.repository_id=r.id) AS folder \
         FROM repo_projects r WHERE r.workspace_id=?",
        [workspace],
    )?
    .iter()
    .map(|row| {
        (
            s(row, "id").to_string(),
            (
                row["generation"].as_i64().unwrap_or(0),
                row["sequence"].as_i64().unwrap_or(0),
                s(row, "folder").to_string(),
            ),
        )
    })
    .collect())
}

/// What of the workspace no longer is as this pass read it. Kept across the
/// pass's writes, so that each reads only what changed since the last.
struct Readings {
    /// The episode and the nested folders of each project the pass read.
    read: BTreeMap<String, (String, BTreeSet<String>)>,
    seen: HashMap<String, Mark>,
    /// Projects read that are at another episode now, or gone.
    moved: BTreeSet<String>,
    /// Projects read that have other projects nested in them now, and so
    /// export something else.
    refolded: BTreeSet<String>,
    /// Projects that take part now and were not read: any import may lead
    /// into them.
    added: BTreeSet<String>,
    /// The `link` job that reads all this again.
    followed_by: Value,
}

impl Readings {
    fn refresh(&mut self, db: &Connection, workspace: &str) -> Result<()> {
        let current = marks(db, workspace)?;
        if current == self.seen {
            return Ok(());
        }
        for id in current.keys().chain(self.seen.keys()) {
            if current.get(id) == self.seen.get(id) {
                continue;
            }
            let episode = if current.contains_key(id) {
                linkable_episode(db, id)?.map(|(episode, _)| episode)
            } else {
                None
            };
            let (changed, holds) = match self.read.get(id) {
                Some((read, _)) => (&mut self.moved, episode.as_ref() == Some(read)),
                None => (&mut self.added, episode.is_none()),
            };
            if holds {
                changed.remove(id);
            } else {
                changed.insert(id.clone());
            }
        }
        let taking_part: Vec<&str> = current
            .keys()
            .filter(|id| self.read.contains_key(*id) || self.added.contains(*id))
            .map(String::as_str)
            .collect();
        let mut nested = nested_folders(db, &taking_part)?;
        self.refolded = self
            .read
            .iter()
            .filter(|(id, (_, read))| {
                let now: BTreeSet<String> =
                    nested.remove(*id).unwrap_or_default().into_iter().collect();
                current.contains_key(*id) && now != *read
            })
            .map(|(id, _)| id.clone())
            .collect();
        self.seen = current;
        Ok(())
    }

    /// Whether project `id` is as this pass read it.
    fn holds(&self, id: &str) -> bool {
        !self.moved.contains(id) && !self.refolded.contains(id)
    }

    /// Whether the whole workspace is.
    fn hold(&self) -> bool {
        self.moved.is_empty() && self.refolded.is_empty() && self.added.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Graphs and export indexes

/// The one place an export index is built: from the project's graph, its
/// package manifests, and `_source_of`, the stored text of its own files at
/// this episode. The resolver reads the graph and the manifests only, so the
/// text is not read today; it is offered because names a file exports from
/// another file are in its text alone. `None` when the resolver panics.
fn build_index(
    graph: &Graph,
    project: &Project,
    manifests: &[PackageManifest],
    _source_of: &xrepo::SourceLoader<'_>,
) -> Option<ExportIndex> {
    crate::jobs::contained("Reading a project's exports", || {
        #[cfg(test)]
        tests::stop_at(tests::Reading::Exports, &project.id);
        Ok(xrepo::exports(
            graph,
            &project.id,
            Some(&project.episode),
            manifests,
        ))
    })
    .ok()
}

/// Read `project`'s graph, build its export index, and drop the graph.
/// `None` when its exports cannot be read ([`build_index`]).
fn index_from_graph(db: &Connection, project: &Project) -> Result<Option<ExportIndex>> {
    crate::phase::phase("link_export_index", || {
        let heads = episode_heads(db, &project.id, &project.episode)?.unwrap_or_default();
        let manifests = manifests(db, &project.id, &heads)?;
        let source_of = |relpath: &str| -> Option<String> {
            blob(db, &project.id, heads.get(relpath)?).ok().flatten()
        };
        let graph = passing(db, &project.id, &project.episode)?;
        Ok(build_index(&graph, project, &manifests, &source_of))
    })
}

/// The stored export index of `project`'s episode, nested projects included.
fn stored_index(db: &Connection, project: &Project) -> Result<Option<ExportIndex>> {
    Ok(one(
        db,
        "SELECT export_index FROM gf_cross_link_state WHERE repository_id=? AND episode=? AND format=?",
        params![project.id, project.episode, LINK_STATE_FORMAT],
    )?
    .and_then(|row| serde_json::from_str(s(&row, "export_index")).ok()))
}

/// The stored surface of `project`'s episode with the nested folders it has
/// now.
fn stored_surface(db: &Connection, project: &Project) -> Result<Option<Surface>> {
    Ok(one(
        db,
        "SELECT surface FROM gf_cross_link_state WHERE repository_id=? AND episode=? AND format=?",
        params![project.id, project.episode, LINK_STATE_FORMAT],
    )?
    .and_then(|row| serde_json::from_str::<Surface>(s(&row, "surface")).ok())
    .filter(|surface| surface.nested == project.nested))
}

/// Store a project's index (`text`, as built from its graph) and surface.
/// What its own imports were last linked against stays: it names the episode
/// it was computed for.
fn store_index(
    db: &Connection,
    workspace: &str,
    project: &Project,
    text: &str,
    surface: &Surface,
) -> Result<()> {
    db.execute(
        "INSERT INTO gf_cross_link_state(repository_id,workspace_id,episode,format,export_index,surface,created_at) \
         VALUES(?,?,?,?,?,?,?) ON CONFLICT(repository_id) DO UPDATE SET workspace_id=excluded.workspace_id,\
         episode=excluded.episode,format=excluded.format,export_index=excluded.export_index,\
         surface=excluded.surface,mentions=NULL,created_at=excluded.created_at",
        params![
            project.id,
            workspace,
            project.episode,
            LINK_STATE_FORMAT,
            text,
            json!(surface).to_string(),
            now()
        ],
    )?;
    Ok(())
}

/// The export indexes this pass has read so far, in the projects' order,
/// which the resolver's candidate lists follow. Each is read at most once,
/// and only when a project that imports from it is linked.
#[derive(Default)]
struct Indexes {
    order: Vec<usize>,
    list: Vec<ExportIndex>,
}

impl Indexes {
    fn insert(&mut self, order: usize, index: ExportIndex) {
        if let Err(at) = self.order.binary_search(&order) {
            self.order.insert(at, order);
            self.list.insert(at, index);
        }
    }
    /// Read `project`'s index, unless it is here; false when it cannot be.
    fn need(&mut self, db: &Connection, project: &Linked) -> Result<bool> {
        if self.order.binary_search(&project.order).is_ok() {
            return Ok(true);
        }
        // Not stored when this pass may not store it, or when a deletion
        // removed it meanwhile.
        let mut index = match stored_index(db, &project.at)? {
            Some(index) => index,
            None => match index_from_graph(db, &project.at)? {
                Some(index) => index,
                None => return Ok(false),
            },
        };
        leave_out(&mut index, &project.at.nested);
        self.insert(project.order, index);
        Ok(true)
    }
    fn forget(&mut self, order: usize) {
        if let Ok(at) = self.order.binary_search(&order) {
            self.order.remove(at);
            self.list.remove(at);
        }
    }
}

/// A project with its surface, at its place in the workspace's order.
struct Linked {
    order: usize,
    at: Project,
    surface: Surface,
}

// ---------------------------------------------------------------------------
// Rows

/// The live link rows of `repository` as its import report: what its last
/// link wrote. Only the persisted fields are filled; [`persist`] reads
/// nothing else.
fn previous_report(db: &Connection, repository: &str, episode: &str) -> Result<xrepo::LinkReport> {
    let text = |row: &Value, field: &str| row[field].as_str().map(str::to_string);
    let line = |row: &Value| row["line"].as_u64().map(|line| line as usize);
    let edges = rows(
        db,
        "SELECT * FROM gf_cross_edges WHERE source_repository_id=? AND valid_to_episode IS NULL ORDER BY id",
        [repository],
    )?
    .iter()
    .map(|row| xrepo::CrossEdge {
        source: xrepo::EdgeEnd {
            repo: repository.to_string(),
            node_id: s(row, "source_node_id").to_string(),
            stable_id: text(row, "source_stable_id"),
            ..Default::default()
        },
        target: xrepo::EdgeEnd {
            repo: s(row, "target_repository_id").to_string(),
            node_id: s(row, "target_node_id").to_string(),
            stable_id: text(row, "target_stable_id"),
            ..Default::default()
        },
        relation: s(row, "relation").to_string(),
        confidence: s(row, "confidence").to_string(),
        derivation: s(row, "derivation").to_string(),
        module_path: s(row, "module_path").to_string(),
        symbol: text(row, "symbol"),
        version_constraint: text(row, "version_constraint"),
        exporter_version: text(row, "exporter_version"),
        version_status: s(row, "version_status").to_string(),
        line: line(row),
    })
    .collect();
    let unresolved = rows(
        db,
        "SELECT * FROM gf_cross_unresolved WHERE source_repository_id=? AND valid_to_episode IS NULL ORDER BY id",
        [repository],
    )?
    .iter()
    .map(|row| {
        let relpath = text(row, "relpath");
        xrepo::UnresolvedImport {
            repo: repository.to_string(),
            node_id: s(row, "source_node_id").to_string(),
            stable_id: text(row, "source_stable_id"),
            // Not stored; the persistence does not read it.
            ecosystem: relpath
                .as_deref()
                .and_then(Ecosystem::of_file)
                .unwrap_or(Ecosystem::Python),
            relpath,
            module_path: s(row, "module_path").to_string(),
            symbol: text(row, "symbol"),
            package: s(row, "package").to_string(),
            reason: s(row, "reason").to_string(),
            candidates: serde_json::from_str(s(row, "candidates")).unwrap_or_default(),
            version_constraint: text(row, "version_constraint"),
            exporter_version: text(row, "exporter_version"),
            line: line(row),
        }
    })
    .collect();
    Ok(xrepo::LinkReport {
        repo: repository.to_string(),
        episode: Some(episode.to_string()),
        edges,
        unresolved,
        ..Default::default()
    })
}

/// The live edges of `source` per project they lead into: the episode pairs
/// they were written for, each with its number of edges.
type Live = HashMap<String, Vec<(String, String, usize)>>;

fn live_edges(db: &Connection, source: &str) -> Result<Live> {
    let mut live = Live::new();
    for row in rows(
        db,
        "SELECT target_repository_id,source_episode,target_episode,count(*) AS edges FROM gf_cross_edges \
         WHERE source_repository_id=? AND valid_to_episode IS NULL \
         GROUP BY target_repository_id,source_episode,target_episode \
         ORDER BY target_repository_id,source_episode,target_episode",
        [source],
    )? {
        live.entry(s(&row, "target_repository_id").to_string())
            .or_default()
            .push((
                s(&row, "source_episode").to_string(),
                s(&row, "target_episode").to_string(),
                row["edges"].as_u64().unwrap_or(0) as usize,
            ));
    }
    Ok(live)
}

fn same_cross_edges(
    db: &Connection,
    source: &str,
    target: &str,
    edges: &[&xrepo::CrossEdge],
) -> Result<bool> {
    const FIELDS: &[&str] = &[
        "source_node_id",
        "source_stable_id",
        "target_node_id",
        "target_stable_id",
        "relation",
        "confidence",
        "derivation",
        "module_path",
        "symbol",
        "line",
        "version_constraint",
        "exporter_version",
        "version_status",
    ];
    let mut previous: Vec<String> = rows(db,
        "SELECT source_node_id,source_stable_id,target_node_id,target_stable_id,relation,confidence,derivation,\
         module_path,symbol,line,version_constraint,exporter_version,version_status FROM gf_cross_edges \
         WHERE source_repository_id=? AND target_repository_id=? AND valid_to_episode IS NULL",
        params![source, target],
    )?.iter().map(|row| json!(FIELDS.iter().map(|field| &row[*field]).collect::<Vec<_>>()).to_string()).collect();
    let mut next: Vec<String> = edges
        .iter()
        .map(|edge| {
            json!([
                edge.source.node_id,
                edge.source.stable_id,
                edge.target.node_id,
                edge.target.stable_id,
                edge.relation,
                edge.confidence,
                edge.derivation,
                edge.module_path,
                edge.symbol,
                edge.line,
                edge.version_constraint,
                edge.exporter_version,
                edge.version_status,
            ])
            .to_string()
        })
        .collect();
    previous.sort_unstable();
    next.sort_unstable();
    Ok(previous == next)
}

/// Whether the live unresolved imports of `source` are `unresolved`.
fn same_unresolved(
    db: &Connection,
    source: &str,
    unresolved: &[xrepo::UnresolvedImport],
) -> Result<bool> {
    const FIELDS: &[&str] = &[
        "source_node_id",
        "source_stable_id",
        "relpath",
        "line",
        "module_path",
        "symbol",
        "package",
        "reason",
        "candidates",
        "version_constraint",
        "exporter_version",
    ];
    let stored = rows(
        db,
        "SELECT source_node_id,source_stable_id,relpath,line,module_path,symbol,package,reason,candidates,\
         version_constraint,exporter_version FROM gf_cross_unresolved \
         WHERE source_repository_id=? AND valid_to_episode IS NULL",
        [source],
    )?;
    if stored.len() != unresolved.len() {
        return Ok(false);
    }
    let mut previous: Vec<String> = stored
        .iter()
        .map(|row| json!(FIELDS.iter().map(|field| &row[*field]).collect::<Vec<_>>()).to_string())
        .collect();
    let mut next: Vec<String> = unresolved
        .iter()
        .map(|import| {
            json!([
                import.node_id,
                import.stable_id,
                import.relpath,
                import.line,
                import.module_path,
                import.symbol,
                import.package,
                import.reason,
                json!(import.candidates).to_string(),
                import.version_constraint,
                import.exporter_version,
            ])
            .to_string()
        })
        .collect();
    previous.sort_unstable();
    next.sort_unstable();
    Ok(previous == next)
}

fn packages_recorded(db: &Connection, workspace: &str, project: &Linked) -> Result<bool> {
    if project.surface.packages.is_empty() {
        return Ok(true);
    }
    let existing = rows(
        db,
        "SELECT workspace_id,ecosystem,name,version FROM gf_cross_packages WHERE repository_id=? AND episode=?",
        params![project.at.id, project.at.episode],
    )?;
    for package in &project.surface.packages {
        let wanted_version = package.version.as_deref();
        let matched = existing.iter().any(|row| {
            s(row, "workspace_id") == workspace
                && s(row, "ecosystem") == package.ecosystem.as_str()
                && s(row, "name") == package.name
                && row["version"].as_str() == wanted_version
        });
        if !matched {
            return Ok(false);
        }
    }
    Ok(true)
}

fn record_packages(db: &Connection, workspace: &str, project: &Linked) -> Result<()> {
    for package in &project.surface.packages {
        db.execute(
            "INSERT INTO gf_cross_packages(workspace_id,repository_id,episode,ecosystem,name,version,created_at) VALUES(?,?,?,?,?,?,?) ON CONFLICT(repository_id,episode,ecosystem,name) DO UPDATE SET workspace_id=excluded.workspace_id,version=excluded.version,created_at=excluded.created_at",
            params![
                workspace,
                project.at.id,
                project.at.episode,
                package.ecosystem.as_str(),
                package.name,
                package.version,
                now()
            ],
        )?;
    }
    Ok(())
}

/// The episodes recorded with `importer`'s unresolved imports: those of the
/// projects one of the imports names, as a candidate or by a package name.
/// The rule is that of the reader of these rows
/// ([`crate::graph_projection::cross_unresolved_toward`]): a project it would
/// never answer for is left out, so the rows are not written again each time
/// that project moves.
fn named_episodes<'a>(
    projects: &[Linked],
    importer: usize,
    unresolved: impl Iterator<Item = (&'a str, &'a [String])>,
) -> BTreeMap<String, String> {
    let mut packages: BTreeSet<&str> = BTreeSet::new();
    let mut candidates: BTreeSet<&str> = BTreeSet::new();
    for (package, named) in unresolved {
        packages.insert(package);
        candidates.extend(named.iter().map(String::as_str));
    }
    let within = |name: &str, outer: &str| {
        name.strip_prefix(outer)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    projects
        .iter()
        .enumerate()
        .filter(|(at, project)| {
            *at != importer
                && (candidates.contains(project.at.id.as_str())
                    || project.surface.packages.iter().any(|own| {
                        packages
                            .iter()
                            .any(|package| within(&own.name, package) || within(package, &own.name))
                    }))
        })
        .map(|(_, project)| (project.at.id.clone(), project.at.episode.clone()))
        .collect()
}

/// What linking one project contributes to the pass's summary.
#[derive(Default)]
struct Counts {
    pairs: Vec<Value>,
    edges: usize,
    unresolved: usize,
}

fn pair(
    importer: &Project,
    exporter: &Project,
    edges: usize,
    inserted: usize,
    closed: usize,
    unchanged: bool,
) -> Value {
    json!({
        "source": importer.id, "target": exporter.id,
        "source_episode": importer.episode, "target_episode": exporter.episode,
        "edges": edges, "inserted": inserted, "closed": closed, "unchanged": unchanged,
    })
}

/// The live unresolved imports of one project that agree in what they were
/// written for and in what they name.
struct Unresolved {
    source_episode: String,
    exporter_episodes: String,
    package: String,
    candidates: Vec<String>,
    imports: usize,
}

fn live_unresolved(db: &Connection, source: &str) -> Result<Vec<Unresolved>> {
    Ok(rows(
        db,
        "SELECT source_episode,exporter_episodes,package,candidates,count(*) AS imports FROM gf_cross_unresolved \
         WHERE source_repository_id=? AND valid_to_episode IS NULL \
         GROUP BY source_episode,exporter_episodes,package,candidates",
        [source],
    )?
    .iter()
    .map(|row| Unresolved {
        source_episode: s(row, "source_episode").to_string(),
        exporter_episodes: s(row, "exporter_episodes").to_string(),
        package: s(row, "package").to_string(),
        candidates: serde_json::from_str(s(row, "candidates")).unwrap_or_default(),
        imports: row["imports"].as_u64().unwrap_or(0) as usize,
    })
    .collect())
}

/// How many edges lead from project `at` into each of `projects`, when all its
/// live rows are at the current episodes; `None` when a project they name
/// moved.
fn settled(
    projects: &[Linked],
    at: usize,
    live: &Live,
    unresolved: &[Unresolved],
) -> Option<Vec<usize>> {
    let importer = &projects[at].at;
    let mut edges = Vec::with_capacity(projects.len());
    for (other, exporter) in projects.iter().enumerate() {
        edges.push(match live.get(&exporter.at.id).map(Vec::as_slice) {
            _ if other == at => 0,
            None => 0,
            Some([(source, target, edges)])
                if *source == importer.episode && *target == exporter.at.episode =>
            {
                *edges
            }
            Some(_) => return None,
        });
    }
    if unresolved
        .iter()
        .any(|import| import.source_episode != importer.episode)
    {
        return None;
    }
    let expected = json!(named_episodes(
        projects,
        at,
        unresolved
            .iter()
            .map(|import| (import.package.as_str(), import.candidates.as_slice())),
    ))
    .to_string();
    unresolved
        .iter()
        .all(|import| import.exporter_episodes == expected)
        .then_some(edges)
}

/// Write `report`, the link of project `at`: idempotent for unchanged episode
/// pairs; when either side moved to a new episode the stale rows are closed
/// with `valid_to_episode` (the new episode of the side that changed) and the
/// pair's edges are written for it. `None`, with nothing written, when a
/// project the rows would name has moved on since this pass read it, or when
/// a project it did not read takes part now.
#[allow(clippy::too_many_arguments)]
fn persist(
    db: &Connection,
    workspace: &str,
    projects: &[Linked],
    at: usize,
    report: &xrepo::LinkReport,
    inputs: &str,
    mentions: &Mentions,
    readings: &Readings,
) -> Result<Option<Counts>> {
    let importer = &projects[at].at;
    let live = live_edges(db, &importer.id)?;
    let mut by_target: HashMap<&str, Vec<&xrepo::CrossEdge>> = HashMap::new();
    for edge in &report.edges {
        by_target.entry(&edge.target.repo).or_default().push(edge);
    }
    let exporters = named_episodes(
        projects,
        at,
        report
            .unresolved
            .iter()
            .map(|import| (import.package.as_str(), import.candidates.as_slice())),
    );
    let involved = |project: &Linked| {
        let id = project.at.id.as_str();
        live.contains_key(id)
            || by_target.contains_key(id)
            || exporters.contains_key(id)
            || project.surface.seen(mentions).is_some()
    };
    if !readings.added.is_empty()
        || !readings.holds(&importer.id)
        || projects.iter().enumerate().any(|(other, project)| {
            other != at && !readings.holds(&project.at.id) && involved(project)
        })
    {
        return Ok(None);
    }
    let stamp = now();
    let mut counts = Counts {
        unresolved: report.unresolved.len(),
        ..Counts::default()
    };
    let mut rewritten = false;
    for (other, exporter) in projects.iter().enumerate() {
        if other == at {
            continue;
        }
        let exporter = &exporter.at;
        let live = live.get(&exporter.id).map_or(&[][..], Vec::as_slice);
        let edges = by_target
            .get(exporter.id.as_str())
            .map_or(&[][..], Vec::as_slice);
        counts.edges += edges.len();
        let current = matches!(live, [(source, target, _)]
            if *source == importer.episode && *target == exporter.episode);
        if (live.is_empty() && edges.is_empty())
            || (current && same_cross_edges(db, &importer.id, &exporter.id, edges)?)
        {
            counts
                .pairs
                .push(pair(importer, exporter, edges.len(), 0, 0, true));
            continue;
        }
        let mut closed = 0;
        let sources: BTreeSet<&str> = live.iter().map(|(source, ..)| source.as_str()).collect();
        for source in sources {
            let to = if source == importer.episode {
                exporter
            } else {
                importer
            };
            closed += db.execute(
                "UPDATE gf_cross_edges SET valid_to_episode=?,valid_to_repository_id=? \
                 WHERE source_repository_id=? AND target_repository_id=? AND source_episode=? AND valid_to_episode IS NULL",
                params![to.episode, to.id, importer.id, exporter.id, source],
            )?;
        }
        // In multi-row statements: a large importer has tens of thousands
        // of edges.
        let mut insert = db.batch(
            "INSERT INTO gf_cross_edges(workspace_id,source_repository_id,source_episode,source_node_id,source_stable_id,\
             target_repository_id,target_episode,target_node_id,target_stable_id,relation,confidence,derivation,\
             module_path,symbol,line,version_constraint,exporter_version,version_status,created_at) VALUES",
            19,
            "",
        );
        for edge in edges {
            insert.push(params![
                workspace,
                importer.id,
                importer.episode,
                edge.source.node_id,
                edge.source.stable_id,
                exporter.id,
                exporter.episode,
                edge.target.node_id,
                edge.target.stable_id,
                edge.relation,
                edge.confidence,
                edge.derivation,
                edge.module_path,
                edge.symbol,
                edge.line.map(|line| line as i64),
                edge.version_constraint,
                edge.exporter_version,
                edge.version_status,
                stamp
            ])?;
        }
        insert.flush()?;
        rewritten = true;
        counts.pairs.push(pair(
            importer,
            exporter,
            edges.len(),
            edges.len(),
            closed,
            false,
        ));
    }
    // Unresolved imports are per importing project; they are written again
    // when it moved, when a pair was linked again, when a project they name
    // moved, or when they are others than before: a project that did not
    // change is linked again after an update, by a resolver that may tell
    // more of them.
    let exporters = json!(exporters).to_string();
    let written = rows(
        db,
        "SELECT DISTINCT source_episode,exporter_episodes FROM gf_cross_unresolved WHERE source_repository_id=? AND valid_to_episode IS NULL",
        [&importer.id],
    )?;
    let stale = written.iter().any(|row| {
        s(row, "source_episode") != importer.episode || s(row, "exporter_episodes") != exporters
    });
    if rewritten || stale || !same_unresolved(db, &importer.id, &report.unresolved)? {
        db.execute(
            "UPDATE gf_cross_unresolved SET valid_to_episode=?,valid_to_repository_id=? \
             WHERE source_repository_id=? AND valid_to_episode IS NULL",
            params![importer.episode, importer.id, importer.id],
        )?;
        let mut insert = db.batch(
            "INSERT INTO gf_cross_unresolved(workspace_id,source_repository_id,source_episode,source_node_id,source_stable_id,\
             relpath,line,module_path,symbol,package,reason,candidates,exporter_episodes,version_constraint,exporter_version,created_at) VALUES",
            16,
            "",
        );
        for import in &report.unresolved {
            insert.push(params![
                workspace,
                importer.id,
                importer.episode,
                import.node_id,
                import.stable_id,
                import.relpath,
                import.line.map(|line| line as i64),
                import.module_path,
                import.symbol,
                import.package,
                import.reason,
                json!(import.candidates).to_string(),
                exporters,
                import.version_constraint,
                import.exporter_version,
                stamp
            ])?;
        }
        insert.flush()?;
    }
    // What this link read and wrote, for the next pass to compare. It
    // updates a stored row only, so a workspace without one gains none.
    db.execute(
        "UPDATE gf_cross_link_state SET inputs=?1,mentions=?2,\
         edges=(SELECT count(*) FROM gf_cross_edges WHERE source_repository_id=?3 AND valid_to_episode IS NULL),\
         unresolved=(SELECT count(*) FROM gf_cross_unresolved WHERE source_repository_id=?3 AND valid_to_episode IS NULL) \
         WHERE repository_id=?3 AND episode=?4 AND format=?5",
        params![
            inputs,
            json!(mentions).to_string(),
            importer.id,
            importer.episode,
            LINK_STATE_FORMAT
        ],
    )?;
    Ok(Some(counts))
}

/// Digest of everything the link of project `at` reads: its episode, and what
/// it can see of each project it imports from, in order.
fn inputs(projects: &[Linked], at: usize, mentions: &Mentions) -> String {
    let importer = &projects[at].at;
    let seen: Vec<Value> = projects
        .iter()
        .enumerate()
        .filter(|(other, _)| *other != at)
        .filter_map(|(_, project)| {
            let seen = project.surface.seen(mentions)?;
            Some(json!([project.at.id, seen]))
        })
        .collect();
    digest(&json!([
        LINK_STATE_FORMAT,
        importer.id,
        importer.episode,
        seen
    ]))
}

// ---------------------------------------------------------------------------
// The pass

/// Link the readable, projected projects of `workspace` against each other as
/// `principal` (a credential's hash) and store the result, one project per
/// transaction. `held` runs first in every write: it fails when the caller no
/// longer holds the work.
///
/// A `pr_scratch` project (a PR copy of a checkout,
/// [`crate::graph_projection::PR_SCRATCH`]) takes part only while no other
/// linkable project, and no newer `pr_scratch` project, exports one of its
/// import roots; when one does, the copy is skipped, its live rows are closed,
/// and the summary lists it under `pr_scratch_skipped`. A principal that may
/// not read every project gets the counts of its own view, and nothing is
/// stored.
///
/// The summary lists the projects linked again (`relinked`), those whose
/// links still hold (`reused`) and those that moved on while the pass ran
/// (`changed_during_run`). The links of the last are left as they were for
/// the `link` job `followed_by`, which this pass queued. So are the links of
/// a project that the resolver cannot read (`failed`); a file that it cannot
/// read is linked by its imports' names alone (`failed_files`).
pub fn link(
    store: &Store,
    workspace: &str,
    principal: &str,
    held: &dyn Fn(&Connection) -> Result<()>,
) -> Result<Value> {
    link_with_probe(store, workspace, principal, held, &|_| Ok(()))
}

/// [`link`] with a read-phase probe invoked inside read-only snapshot phases.
pub fn link_with_probe(
    store: &Store,
    workspace: &str,
    principal: &str,
    held: &dyn Fn(&Connection) -> Result<()>,
    on_read: &dyn Fn(&Connection) -> Result<()>,
) -> Result<Value> {
    Pass {
        store,
        workspace,
        principal,
        held,
        on_read,
        incremental: true,
    }
    .run()
}

/// [`link`] that rebuilds every export index from the graphs and links every
/// project's imports again, against every other project, whatever changed.
pub fn link_full(
    store: &Store,
    workspace: &str,
    principal: &str,
    held: &dyn Fn(&Connection) -> Result<()>,
) -> Result<Value> {
    Pass {
        store,
        workspace,
        principal,
        held,
        on_read: &|_| Ok(()),
        incremental: false,
    }
    .run()
}

/// The import step of a leased `link` job. Every write checks the lease and
/// renews it.
pub fn run(store: &Store, job: &Job) -> Result<Value> {
    let summary = link(store, &job.workspace, &job.principal_hash, &|db| {
        jobs::leased(db, job)?;
        jobs::renew(db, job)
    })?;
    let count = |field: &str| summary[field].as_array().map_or(0, Vec::len);
    let mut result = json!({
        "edges": summary["edges"],
        "unresolved": summary["unresolved"],
        "pairs": count("pairs"),
        "repositories": count("repositories"),
        "hidden_repositories": summary["hidden_repositories"],
        "unprojected_repositories": summary["unprojected_repositories"],
        "relinked": summary["relinked"],
        "reused": summary["reused"],
        "trigger": job.payload["trigger"],
        "episode": job.payload["episode"],
    });
    for field in [
        "skipped",
        "changed_during_run",
        "followed_by",
        "failed",
        "failed_files",
        "failed_files_total",
    ] {
        if let Some(value) = summary.get(field) {
            result[field] = value.clone();
        }
    }
    Ok(result)
}

/// Whether a workspace's links are those of its current files ([`linking`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Linking {
    /// Every project's stored link is at its current files and at those of
    /// the projects it imports from, and no `link` job waits or runs. A
    /// workspace with fewer than two projects has nothing to link.
    pub finished: bool,
    /// The workspace has stored links. Without them, what is not finished
    /// was never begun.
    pub started: bool,
    /// The projects that are behind, of those the caller may read. Empty
    /// although `finished` is false when the others are, or when only a job
    /// waits.
    pub behind: Vec<Behind>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Behind {
    pub repository_id: String,
    pub name: String,
}

/// Whether linking `p`'s workspace is finished. Links are stored one project
/// at a time, so while a `link` job runs, or after one that stopped, some
/// projects are linked at their current files and others are not: a program
/// that reports on links asks this first. It reads what the next pass would,
/// without a graph, and writes nothing.
///
/// Whether it is finished is said of the whole workspace. The projects that
/// are behind are named only as far as `p` may read them
/// ([`repo_readable`]); that there are others is not said.
pub fn linking(db: &Connection, p: &Principal) -> Result<Linking> {
    let workspace = p.workspace.as_str();
    // Every project takes part, whoever asks: an owner's view.
    let everyone = Principal::shared(workspace, &p.credential, &p.hash, "owner");
    let View {
        projects: found,
        unprojected,
        scratch,
        ..
    } = view(db, workspace, &everyone)?;
    // Projects with files whose first graph is still to be built.
    let mut behind: BTreeSet<String> = BTreeSet::new();
    for id in unprojected {
        let files = one(
            db,
            "SELECT 1 AS yes FROM repo_heads WHERE repository_id=? LIMIT 1",
            [&id],
        )?;
        if files.is_some() && !scratch.contains(&id) {
            behind.insert(id);
        }
    }
    let taking_part = found
        .iter()
        .filter(|project| !scratch.contains(&project.id))
        .count();
    if taking_part + behind.len() < 2 {
        return Ok(Linking {
            finished: true,
            started: false,
            behind: Vec::new(),
        });
    }
    let row = one(
        db,
        "SELECT (SELECT count(*) FROM gf_cross_link_state WHERE workspace_id=?1) AS stored,\
         (SELECT count(*) FROM am_jobs j JOIN repo_projects r ON r.id=j.repository_id WHERE r.workspace_id=?1 \
          AND j.memory_namespace IS NULL AND j.kind='link' AND j.state IN ('queued','retry','running')) AS open",
        [workspace],
    )?
    .unwrap_or_default();
    let some = |field: &str| row[field].as_u64().unwrap_or(0) > 0;
    behind.extend(
        found
            .iter()
            .filter(|project| !project.current && !scratch.contains(&project.id))
            .map(|project| project.id.clone()),
    );
    if !some("stored") {
        // Never linked, or its projects export nothing: only a job tells. One
        // that ran for a key that may not read every project stored nothing,
        // whatever it found.
        let done = rows(
            db,
            "SELECT j.result FROM am_jobs j JOIN repo_projects r ON r.id=j.repository_id WHERE r.workspace_id=? \
             AND j.memory_namespace IS NULL AND j.kind='link' AND j.state='complete'",
            [workspace],
        )?
        .iter()
        .any(|job| {
            let result: Value = serde_json::from_str(s(job, "result")).unwrap_or_default();
            result["hidden_repositories"].as_u64().unwrap_or(0) == 0
        });
        return Ok(Linking {
            finished: done && !some("open") && behind.is_empty(),
            started: false,
            behind: Vec::new(),
        });
    }
    let mut projects = Vec::with_capacity(found.len());
    for (order, at) in found.into_iter().enumerate() {
        match stored_surface(db, &at)? {
            Some(surface) => projects.push(Linked { order, at, surface }),
            None if scratch.contains(&at.id) => {}
            // Those that import from it are behind too: they were linked
            // against what it exported before.
            None => {
                behind.insert(at.id);
            }
        }
    }
    let (_, projects) = shadowed(projects, &scratch);
    if projects.len() >= 2 {
        for (at, project) in projects.iter().enumerate() {
            if !matches!(
                stored_link(db, &projects, at)?,
                Some(Stored::Settled { .. })
            ) {
                behind.insert(project.at.id.clone());
            }
        }
    }
    let finished = behind.is_empty() && !some("open");
    let mut named = Vec::new();
    for id in behind {
        if repo_readable(db, p, &id)? {
            let name = one(db, "SELECT name FROM repo_projects WHERE id=?", [&id])?
                .map(|row| s(&row, "name").to_string())
                .unwrap_or_default();
            named.push(Behind {
                repository_id: id,
                name,
            });
        }
    }
    named.sort_by(|a, b| (&a.name, &a.repository_id).cmp(&(&b.name, &b.repository_id)));
    Ok(Linking {
        finished,
        started: true,
        behind: named,
    })
}

/// The line `graphicle status` prints for people while linking is unfinished,
/// or `None`: also when the workspace was never linked, or when that cannot be
/// told, which must not fail the status.
pub fn status_line(store: &Store, session: &crate::local::Session) -> Option<String> {
    const SHOWN: usize = 5;
    let found = store
        .authorized_read(&session.workspace, &session.capability, "read", |db, p| {
            linking(db, p)
        })
        .ok()?;
    if found.finished || !found.started {
        return None;
    }
    let names: Vec<&str> = found
        .behind
        .iter()
        .take(SHOWN)
        .map(|project| project.name.as_str())
        .collect();
    let which = match (names.is_empty(), found.behind.len().saturating_sub(SHOWN)) {
        (true, _) => "not finished".to_string(),
        (false, 0) => format!("not finished for {}", names.join(", ")),
        (false, more) => format!("not finished for {} and {more} more", names.join(", ")),
    };
    Some(format!(
        "{:<10}{which}: answers may follow older links between projects (graphicle sync --wait finishes them)",
        "Links"
    ))
}

/// Queue the workspace's `link` job after a sync back to an `episode` of
/// `repository` that was recorded before: no projection runs, so none queues
/// it, while the links still are those of the episode the sync left.
/// `None` when the project's links are at `episode`, or when it has none, and
/// no `link` job runs: one that does may be linking the episode the sync left,
/// and has not stored it yet.
pub fn enqueue_when_behind(
    db: &Connection,
    repository: &str,
    p: &Principal,
    episode: &str,
) -> Result<Option<Value>> {
    let behind = one(
        db,
        "SELECT 1 AS yes FROM gf_cross_link_state WHERE repository_id=?1 AND episode<>?2 \
         UNION ALL SELECT 1 AS yes FROM am_jobs j JOIN repo_projects r ON r.id=j.repository_id \
         WHERE r.workspace_id=?3 AND j.memory_namespace IS NULL AND j.kind='link' AND j.state='running' LIMIT 1",
        params![repository, episode, p.workspace],
    )?;
    behind
        .map(|_| jobs::enqueue_link(db, repository, p, episode))
        .transpose()
}

/// The stored link of project `at`, when it still holds: its last link read
/// what a link would read now, and its live rows are still the ones that link
/// wrote. Rows are only ever closed or deleted, never edited, so their numbers
/// tell.
fn stored_link(db: &Connection, projects: &[Linked], at: usize) -> Result<Option<Stored>> {
    let importer = &projects[at].at;
    let Some(row) = one(
        db,
        "SELECT mentions,inputs,edges,unresolved FROM gf_cross_link_state WHERE repository_id=? AND episode=? AND format=?",
        params![importer.id, importer.episode, LINK_STATE_FORMAT],
    )?
    else {
        return Ok(None);
    };
    let Ok(mentions) = serde_json::from_str::<Mentions>(s(&row, "mentions")) else {
        return Ok(None);
    };
    let inputs = inputs(projects, at, &mentions);
    if row["inputs"].as_str() != Some(inputs.as_str()) {
        return Ok(None);
    }
    let live = live_edges(db, &importer.id)?;
    let open = live_unresolved(db, &importer.id)?;
    // Rows of another episode of its own are not what this link wrote, even
    // when their numbers agree.
    if live
        .values()
        .flatten()
        .map(|(source, ..)| source)
        .chain(open.iter().map(|import| &import.source_episode))
        .any(|source| *source != importer.episode)
    {
        return Ok(None);
    }
    let edges: usize = live.values().flatten().map(|(_, _, edges)| edges).sum();
    let unresolved: usize = open.iter().map(|import| import.imports).sum();
    if row["edges"].as_u64() != Some(edges as u64)
        || row["unresolved"].as_u64() != Some(unresolved as u64)
    {
        return Ok(None);
    }
    Ok(Some(match settled(projects, at, &live, &open) {
        Some(edges) => Stored::Settled { edges, unresolved },
        None => Stored::Moved {
            edges,
            unresolved,
            inputs,
            mentions,
        },
    }))
}

struct Pass<'a> {
    store: &'a Store,
    workspace: &'a str,
    principal: &'a str,
    held: &'a dyn Fn(&Connection) -> Result<()>,
    on_read: &'a dyn Fn(&Connection) -> Result<()>,
    incremental: bool,
}

impl Pass<'_> {
    /// Write with `f`, once the caller still holds the work and `readings`
    /// tells what changed. Whatever did is queued to be read again in the same
    /// transaction, each time: a job queued before may have run by now, beside
    /// this pass.
    fn write<T>(
        &self,
        readings: &mut Readings,
        f: impl FnOnce(&Connection, &Readings) -> Result<T>,
    ) -> Result<T> {
        self.store.transaction(|db| {
            (self.held)(db)?;
            let p = authorize_hash(db, self.workspace, self.principal, "read")?;
            readings.refresh(db, self.workspace)?;
            if !readings.hold() {
                readings.followed_by = self.follow(db, &p)?;
            }
            f(db, readings)
        })
    }

    fn run(&self) -> Result<Value> {
        let View {
            projects: found,
            hidden,
            unprojected,
            scratch,
            mut readings,
        } = self.store.read(|db| {
            (self.on_read)(db)?;
            let p = authorize_hash(db, self.workspace, self.principal, "read")?;
            view(db, self.workspace, &p)
        })?;
        // Links need two sides: with fewer than two linkable projects there
        // is no pair to link and nothing is recorded.
        let too_few = |projects: &[&Project]| {
            json!({
                "repositories": projects.iter().map(|project| json!({
                    "id": project.id, "name": project.name, "episode": project.episode,
                    "current": project.current, "packages": [], "exported_modules": 0,
                })).collect::<Vec<_>>(),
                "pairs": [],
                "edges": 0,
                "unresolved": 0,
                "hidden_repositories": hidden,
                "persisted": hidden == 0,
                "unprojected_repositories": unprojected,
                "skipped": FEWER_THAN_TWO,
            })
        };
        if found.len() < 2 {
            return Ok(too_few(&found.iter().collect::<Vec<_>>()));
        }
        // A restricted view cannot establish that a package has one exporter
        // in the workspace. It must not overwrite links or unresolved
        // evidence produced with the complete view.
        let complete = hidden == 0;
        let mut indexes = Indexes::default();
        let (projects, mut failed) = self.surfaces(found, complete, &mut indexes, &mut readings)?;
        let (shadowed, projects) = shadowed(projects, &scratch);
        for copy in &shadowed {
            indexes.forget(copy.order);
        }
        let skipped: Vec<&str> = shadowed.iter().map(|copy| copy.at.id.as_str()).collect();
        if complete && (!shadowed.is_empty() || projects.len() >= 2) {
            let need_write = if self.incremental {
                self.store.read(|db| {
                    for copy in &shadowed {
                        let has_live = one(
                            db,
                            "SELECT 1 AS yes FROM gf_cross_edges WHERE (source_repository_id=?1 OR target_repository_id=?1) AND valid_to_episode IS NULL \
                             UNION ALL SELECT 1 AS yes FROM gf_cross_unresolved WHERE source_repository_id=?1 AND valid_to_episode IS NULL LIMIT 1",
                            [&copy.at.id],
                        )?
                        .is_some();
                        if has_live {
                            return Ok(true);
                        }
                    }
                    if projects.len() >= 2 {
                        for project in &projects {
                            if !packages_recorded(db, self.workspace, project)? {
                                return Ok(true);
                            }
                        }
                        for at in 0..projects.len() {
                            if !matches!(stored_link(db, &projects, at)?, Some(Stored::Settled { .. })) {
                                return Ok(true);
                            }
                        }
                    }
                    Ok(false)
                })?
            } else {
                true
            };
            if need_write {
                self.write(&mut readings, |db, readings| {
                    // Which copies are skipped depends on what every project
                    // exports.
                    if !readings.hold() {
                        return Ok(());
                    }
                    for copy in &shadowed {
                        close_copy(db, &copy.at)?;
                    }
                    if projects.len() >= 2 {
                        for project in &projects {
                            record_packages(db, self.workspace, project)?;
                        }
                    }
                    Ok(())
                })?;
            }
        }
        if projects.len() < 2 {
            let mut summary = too_few(&projects.iter().map(|p| &p.at).collect::<Vec<_>>());
            summary["pr_scratch_skipped"] = json!(skipped);
            if !failed.is_empty() {
                summary["failed"] = json!(failed);
            }
            if !readings.followed_by.is_null() {
                summary["followed_by"] = readings.followed_by;
            }
            return Ok(summary);
        }

        let mut total = Counts::default();
        let mut relinked = Vec::new();
        let mut reused = Vec::new();
        let mut changed = Vec::new();
        let mut unread: Vec<(&str, String)> = Vec::new();
        for (at, importer) in projects.iter().enumerate() {
            let id = importer.at.id.as_str();
            let stored = if self.incremental {
                self.store.read(|db| stored_link(db, &projects, at))?
            } else {
                None
            };
            let again = stored.is_none();
            let counts = match stored {
                // A restricted view reports the stored counts only: they are
                // those of a link that read nothing outside the view.
                Some(Stored::Settled { edges, unresolved }) => Some(Counts {
                    edges: edges.iter().sum(),
                    unresolved,
                    pairs: projects
                        .iter()
                        .zip(&edges)
                        .enumerate()
                        .filter(|(other, _)| *other != at)
                        .map(|(_, (exporter, edges))| {
                            pair(&importer.at, &exporter.at, *edges, 0, 0, true)
                        })
                        .collect(),
                }),
                Some(Stored::Moved {
                    edges, unresolved, ..
                }) if !complete => Some(Counts {
                    edges,
                    unresolved,
                    ..Counts::default()
                }),
                Some(Stored::Moved {
                    inputs, mentions, ..
                }) => self.write(&mut readings, |db, readings| {
                    let report = previous_report(db, id, &importer.at.episode)?;
                    persist(
                        db,
                        self.workspace,
                        &projects,
                        at,
                        &report,
                        &inputs,
                        &mentions,
                        readings,
                    )
                })?,
                // Nothing would be written: left to the job that follows.
                None if !readings.added.is_empty() => None,
                None => {
                    let Some((report, mentions)) = self.resolve(&projects, at, &mut indexes)?
                    else {
                        failed.push(id.to_string());
                        continue;
                    };
                    unread.extend(report.failed_files.iter().map(|path| (id, path.clone())));
                    if complete {
                        let inputs = inputs(&projects, at, &mentions);
                        self.write(&mut readings, |db, readings| {
                            persist(
                                db,
                                self.workspace,
                                &projects,
                                at,
                                &report,
                                &inputs,
                                &mentions,
                                readings,
                            )
                        })?
                    } else {
                        Some(Counts {
                            edges: report.edges.len(),
                            unresolved: report.unresolved.len(),
                            ..Counts::default()
                        })
                    }
                }
            };
            let Some(counts) = counts else {
                changed.push(id);
                continue;
            };
            if again {
                relinked.push(id);
            } else {
                reused.push(id);
            }
            total.edges += counts.edges;
            total.unresolved += counts.unresolved;
            if complete {
                total.pairs.extend(counts.pairs);
            }
        }
        let mut summary = json!({
            "repositories": projects.iter().map(|project| json!({
                "id": project.at.id, "name": project.at.name, "episode": project.at.episode,
                "current": project.at.current,
                "packages": project.surface.packages.iter().map(|package| json!({
                    "ecosystem": package.ecosystem.as_str(), "name": package.name,
                    "version": package.version,
                })).collect::<Vec<_>>(),
                "exported_modules": project.surface.modules,
            })).collect::<Vec<_>>(),
            "pairs": total.pairs,
            "edges": total.edges,
            "unresolved": total.unresolved,
            "hidden_repositories": hidden,
            "persisted": complete,
            "unprojected_repositories": unprojected,
            "incremental": self.incremental,
            "relinked": relinked,
            "reused": reused,
        });
        if !skipped.is_empty() {
            summary["pr_scratch_skipped"] = json!(skipped);
        }
        if !changed.is_empty() {
            summary["changed_during_run"] = json!(changed);
        }
        if !failed.is_empty() {
            summary["failed"] = json!(failed);
        }
        if !unread.is_empty() {
            summary["failed_files_total"] = json!(unread.len());
            summary["failed_files"] = json!(
                unread
                    .iter()
                    .take(MAX_FAILED_FILES)
                    .map(|(project, path)| json!({"project": project, "path": path}))
                    .collect::<Vec<_>>()
            );
        }
        if !readings.followed_by.is_null() {
            summary["followed_by"] = readings.followed_by;
        }
        Ok(summary)
    }

    /// Every project's surface: the stored one of its episode, else one built
    /// from its graph and stored at once, so that a pass stopped here does
    /// not read that graph again.
    ///
    /// Link state is stored only for a workspace with something to link: one
    /// whose projects export nothing (one of conversations only, for example)
    /// gains no rows. An index that waits for that is empty.
    ///
    /// Beside them the ids of the projects whose exports cannot be read:
    /// they take no part, and what is stored of them stays.
    fn surfaces(
        &self,
        found: Vec<Project>,
        complete: bool,
        indexes: &mut Indexes,
        readings: &mut Readings,
    ) -> Result<(Vec<Linked>, Vec<String>)> {
        let mut projects: Vec<Linked> = Vec::with_capacity(found.len());
        let mut failed = Vec::new();
        let mut waiting: Vec<(usize, String)> = Vec::new();
        let mut exporting = false;
        for at in found {
            let order = projects.len();
            let stored = if self.incremental {
                self.store.read(|db| {
                    if let Some(surface) = stored_surface(db, &at)? {
                        return Ok(Some((surface, None)));
                    }
                    // The index is stored, for other nested folders.
                    let Some(mut index) = stored_index(db, &at)? else {
                        return Ok(None);
                    };
                    leave_out(&mut index, &at.nested);
                    let surface = Surface::of(&mut index, &at.nested);
                    let text = json!(surface).to_string();
                    Ok(Some((surface, Some(text))))
                })?
            } else {
                None
            };
            let surface = match stored {
                Some((surface, refolded)) => {
                    if let Some(text) = refolded.filter(|_| complete) {
                        self.write(readings, |db, readings| {
                            if readings.holds(&at.id) {
                                db.execute(
                                    "UPDATE gf_cross_link_state SET surface=? WHERE repository_id=? AND episode=? AND format=?",
                                    params![text, at.id, at.episode, LINK_STATE_FORMAT],
                                )?;
                            }
                            Ok(())
                        })?;
                    }
                    surface
                }
                None => {
                    let Some(mut index) = self.store.read(|db| index_from_graph(db, &at))? else {
                        failed.push(at.id);
                        continue;
                    };
                    let text = serde_json::to_string(&index)?;
                    leave_out(&mut index, &at.nested);
                    let surface = Surface::of(&mut index, &at.nested);
                    if complete {
                        waiting.push((order, text));
                    }
                    if !complete || surface.is_empty() {
                        // It may never be stored: kept, not built again.
                        indexes.insert(order, index);
                    }
                    surface
                }
            };
            exporting |= !surface.is_empty();
            projects.push(Linked { order, at, surface });
            if exporting {
                for (order, text) in waiting.drain(..) {
                    let project = &projects[order];
                    self.write(readings, |db, readings| {
                        if readings.holds(&project.at.id) {
                            store_index(db, self.workspace, &project.at, &text, &project.surface)?;
                        }
                        Ok(())
                    })?;
                }
            }
        }
        Ok((projects, failed))
    }

    /// Resolve the imports of project `at` against the projects it may import
    /// from (a full pass: against every other). Its graph is read here and
    /// dropped on return. `None` when the resolver panics on one of them.
    fn resolve(
        &self,
        projects: &[Linked],
        at: usize,
        indexes: &mut Indexes,
    ) -> Result<Option<(xrepo::LinkReport, Mentions)>> {
        let importer = &projects[at].at;
        let resolved = crate::phase::phase("link_imports", || {
            self.store.read(|db| {
                (self.on_read)(db)?;
                // The indexes first: one that must be built needs a graph of
                // its own, which is gone before the importer's is read.
                if !self.incremental {
                    for (other, project) in projects.iter().enumerate() {
                        if other != at && !indexes.need(db, project)? {
                            return Ok(None);
                        }
                    }
                }
                let graph = passing(db, &importer.id, &importer.episode)?;
                let mentions = Mentions::of(&graph);
                if self.incremental {
                    for (other, project) in projects.iter().enumerate() {
                        if other != at
                            && project.surface.seen(&mentions).is_some()
                            && !indexes.need(db, project)?
                        {
                            return Ok(None);
                        }
                    }
                }
                let heads = episode_heads(db, &importer.id, &importer.episode)?.unwrap_or_default();
                let manifests = manifests(db, &importer.id, &heads)?;
                let importing = xrepo::importing_relpaths(&graph);
                let shas: Vec<&str> = importing
                    .iter()
                    .filter_map(|relpath| heads.get(relpath).map(String::as_str))
                    .collect();
                let blobs = crate::store::blobs_batch(db, &importer.id, &shas)?;
                let source_of = |relpath: &str| -> Option<String> {
                    heads.get(relpath).and_then(|sha| blobs.get(sha)).cloned()
                };
                let lookup = xrepo::ExportLookup::from_slice(&indexes.list);
                let report = crate::jobs::contained("Linking a project's imports", || {
                    #[cfg(test)]
                    tests::stop_at(tests::Reading::Imports, &importer.id);
                    Ok(xrepo::link_with_lookup(
                        &graph,
                        &importer.id,
                        Some(&importer.episode),
                        &manifests,
                        &lookup,
                        &source_of,
                    ))
                });
                Ok(report.ok().map(|report| (report, mentions)))
            })
        })?;
        let Some((report, mut mentions)) = resolved else {
            return Ok(None);
        };
        // A link into a project the names did not lead to: they do not
        // describe this project's imports, so it depends on every project.
        let seen: BTreeSet<&str> = projects
            .iter()
            .filter(|project| project.surface.seen(&mentions).is_some())
            .map(|project| project.at.id.as_str())
            .collect();
        let beyond = report
            .edges
            .iter()
            .map(|edge| edge.target.repo.as_str())
            .chain(
                report
                    .unresolved
                    .iter()
                    .flat_map(|import| import.candidates.iter().map(String::as_str)),
            )
            .any(|id| !seen.contains(id));
        if beyond {
            mentions.all = true;
        }
        Ok(Some((report, mentions)))
    }

    /// Queue the `link` job that reads what changed while this pass ran, and
    /// return its id. What changed it mostly queued one itself, but that one
    /// may have run already, beside this pass.
    fn follow(&self, db: &Connection, p: &Principal) -> Result<Value> {
        for row in rows(
            db,
            "SELECT id FROM repo_projects WHERE workspace_id=? ORDER BY created_at,id",
            [self.workspace],
        )? {
            let id = s(&row, "id");
            if repo_readable(db, p, id)? {
                let episode = crate::graph_projection::current_episode(db, id)?;
                return Ok(jobs::enqueue_link(db, id, p, &episode)?["id"].clone());
            }
        }
        Ok(Value::Null)
    }
}

/// A project's stored link that still holds.
enum Stored {
    /// Its rows are at the current episodes: there is nothing to write.
    /// How many edges lead into each project, in their order.
    Settled {
        edges: Vec<usize>,
        unresolved: usize,
    },
    /// A project it links into, or names, has a new episode that exports the
    /// same names: its rows move to that episode, without its graph.
    Moved {
        edges: usize,
        unresolved: usize,
        inputs: String,
        mentions: Mentions,
    },
}

/// Split off the PR scratch copies that take no part. A second exporter of a
/// package would make every import of it from a third project unresolved as
/// `ambiguous_exporters`, so a copy takes part only while no other linkable
/// project exports one of its import roots. Among copies of one package the
/// newest exports it: `graphicle pr` keeps a scratch project per folder
/// project now, beside any `git:` copy an earlier run registered. The skip is
/// per project: a copy that shares one root is skipped whole.
fn shadowed(projects: Vec<Linked>, scratch: &BTreeSet<String>) -> (Vec<Linked>, Vec<Linked>) {
    let mut claimed: BTreeSet<(Ecosystem, String)> = projects
        .iter()
        .filter(|project| !scratch.contains(&project.at.id))
        .flat_map(|project| project.surface.roots())
        .collect();
    let mut skipped: BTreeSet<usize> = BTreeSet::new();
    // `projects` is in creation order: the newest copy first.
    for copy in projects
        .iter()
        .rev()
        .filter(|project| scratch.contains(&project.at.id))
    {
        let own = copy.surface.roots();
        if own.iter().any(|root| claimed.contains(root)) {
            skipped.insert(copy.order);
        } else {
            claimed.extend(own);
        }
    }
    projects
        .into_iter()
        .partition(|project| skipped.contains(&project.order))
}

/// Close the live rows of a skipped copy at its episode (never delete them).
fn close_copy(db: &Connection, copy: &Project) -> Result<()> {
    db.execute(
        "UPDATE gf_cross_edges SET valid_to_episode=?1,valid_to_repository_id=?2 \
         WHERE (source_repository_id=?2 OR target_repository_id=?2) AND valid_to_episode IS NULL",
        params![copy.episode, copy.id],
    )?;
    db.execute(
        "UPDATE gf_cross_unresolved SET valid_to_episode=?1,valid_to_repository_id=?2 \
         WHERE source_repository_id=?2 AND valid_to_episode IS NULL",
        params![copy.episode, copy.id],
    )?;
    // Its rows no longer describe its last link.
    db.execute(
        "UPDATE gf_cross_link_state SET inputs=NULL WHERE repository_id=?",
        [&copy.id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a pass reads of a project.
    #[derive(Clone, Copy, PartialEq)]
    pub(super) enum Reading {
        Exports,
        Imports,
    }

    thread_local! {
        /// Where the resolver panics in this thread: no input is known to
        /// make it.
        static STOPS: std::cell::RefCell<Option<(Reading, String)>> =
            const { std::cell::RefCell::new(None) };
    }

    pub(super) fn stop_at(reading: Reading, project: &str) {
        let stops = STOPS.with_borrow(|at| {
            at.as_ref()
                .is_some_and(|(what, id)| *what == reading && id == project)
        });
        assert!(!stops, "this test's stop");
    }

    #[test]
    fn a_project_that_cannot_be_read_is_named_and_its_links_stay() {
        use graphicle_memory::text::sha256;
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let made = store.create_workspace("Links").unwrap();
        let (workspace, key) = (s(&made, "id"), s(&made, "capability"));
        let register = |name: &str| {
            let project = store
                .register(workspace, key, &json!({"project_key":name,"name":name}))
                .unwrap();
            s(&project, "id").to_string()
        };
        let commit = |project: &str, name: &str, code: &str| {
            let files = [
                (
                    "pyproject.toml".to_string(),
                    format!(
                        "[project]\nname = \"{name}\"\nversion = \"1.0\"\ndependencies = [\"lib\"]\n"
                    ),
                ),
                (format!("{name}/__init__.py"), String::new()),
                (format!("{name}/core.py"), code.to_string()),
            ];
            let state = store
                .project_status(workspace, key, &json!({"repository_id":project}))
                .unwrap();
            let begin = store
                .sync_prepare(
                    workspace,
                    key,
                    &json!({"repository_id":project,"expected_snapshot":state["repository"]["snapshot"],
                        "manifest":files.iter().map(|(path, text)| json!({"path":path,
                            "sha256":sha256(text.as_bytes()),"bytes":text.len()})).collect::<Vec<_>>()}),
                )
                .unwrap();
            let missing = begin["missing"].as_array().unwrap();
            store
                .sync_upload(
                    workspace,
                    key,
                    &json!({"repository_id":project,"sync_id":begin["sync_id"],
                        "files":files.iter().filter(|(path, _)| missing.contains(&json!(path)))
                            .map(|(path, text)| json!({"path":path,"content":text})).collect::<Vec<_>>()}),
                )
                .unwrap();
            store
                .sync_commit(
                    workspace,
                    key,
                    &json!({"repository_id":project,"sync_id":begin["sync_id"]}),
                )
                .unwrap();
        };
        // Projections, then the one `link` job they queue.
        let link = || {
            while let Some(job) = store.lease_job_excluding(&["link"]).unwrap() {
                let result = jobs::run_projection(&store, &job);
                assert!(result.is_ok(), "{result:?}");
                store.finish_job(&job, result).unwrap();
            }
            let job = store.lease_job_excluding(&["project"]).unwrap().unwrap();
            let result = run(&store, &job).unwrap();
            store.finish_job(&job, Ok(result.clone())).unwrap();
            result
        };
        // The live links between projects: from, to.
        let links = || -> Vec<(String, String)> {
            store
                .read(|db| {
                    Ok(rows(
                        db,
                        "SELECT DISTINCT source_repository_id AS a,target_repository_id AS b FROM gf_cross_edges WHERE valid_to_episode IS NULL",
                        [],
                    )?
                    .iter()
                    .map(|row| (s(row, "a").to_string(), s(row, "b").to_string()))
                    .collect())
                })
                .unwrap()
        };
        let uses = "from lib.core import load\n\ndef run():\n    return load()\n";
        let [lib, one, two] = ["lib", "one", "two"].map(register);
        commit(&lib, "lib", "def load():\n    return 1\n");
        commit(&one, "one", uses);
        let first = link();
        assert!(first.get("failed").is_none(), "{first}");
        assert_eq!(links(), [(one.clone(), lib.clone())]);

        // The exporter changes and cannot be read: its links stay.
        commit(
            &lib,
            "lib",
            "def load():\n    return 2\n\ndef store():\n    return 3\n",
        );
        STOPS.set(Some((Reading::Exports, lib.clone())));
        let passed = link();
        assert_eq!(passed["failed"], json!([lib]), "{passed}");
        assert_eq!(links(), [(one.clone(), lib.clone())]);
        // An importer cannot be read: the other is linked.
        commit(&lib, "lib", "def load():\n    return 4\n");
        commit(&two, "two", uses);
        commit(
            &one,
            "one",
            &format!("{uses}\ndef more():\n    return run()\n"),
        );
        STOPS.set(Some((Reading::Imports, one.clone())));
        let passed = link();
        assert_eq!(passed["failed"], json!([one]), "{passed}");
        let both = BTreeSet::from([(one.clone(), lib.clone()), (two, lib)]);
        assert_eq!(links().into_iter().collect::<BTreeSet<_>>(), both);
        // Nothing stands in the way any more.
        STOPS.set(None);
        commit(
            &one,
            "one",
            &format!("{uses}\ndef again():\n    return run()\n"),
        );
        let passed = link();
        assert!(passed.get("failed").is_none(), "{passed}");
        assert_eq!(links().into_iter().collect::<BTreeSet<_>>(), both);
    }

    fn mentions(names: &[&str]) -> Mentions {
        Mentions {
            all: false,
            names: names.iter().map(|name| plain(name)).collect(),
        }
    }

    #[test]
    fn an_import_reaches_its_root_in_every_spelling() {
        // The stub node's id for `from alib.core import x`.
        assert!(mentions(&["alib_core"]).reach(&Spelled::of("alib")));
        assert!(mentions(&["alib"]).reach(&Spelled::of("alib")));
        assert!(mentions(&["google_cloud_storage"]).reach(&Spelled::of("google.cloud")));
        // Node: the stub names the package, the root may be scoped.
        assert!(mentions(&["scope_ui"]).reach(&Spelled::of("@scope/ui")));
        assert!(mentions(&["@scope/ui/button"]).reach(&Spelled::of("@scope/ui")));
        // Go: `go_pkg_` and the path with `_` for every other character.
        assert!(mentions(&["example_com_mod_store"]).reach(&Spelled::of("example.com/mod")));
        assert!(!mentions(&["blib_core"]).reach(&Spelled::of("alib")));
        assert!(!mentions(&["alibi"]).reach(&Spelled::of("alib")));
        // One too many, never one too few.
        assert!(mentions(&["core_utils"]).reach(&Spelled::of("core")));
        assert!(
            Mentions {
                all: true,
                ..Mentions::default()
            }
            .reach(&Spelled::of("anything"))
        );
    }

    #[test]
    fn a_surface_changes_for_those_who_see_the_changed_root_only() {
        let package = |name: &str| -> PackageIdentity {
            serde_json::from_value(json!({
                "ecosystem": "python", "name": name, "root": name, "manifest": format!("{name}/pyproject.toml"),
                "import_roots": [name],
            }))
            .unwrap()
        };
        let index = |symbol: &str| -> ExportIndex {
            let module = |path: &str, symbol: &str| {
                json!({"module_path": path, "node_id": path, "relpath": format!("{path}.py"), "derivation": "path",
                    "symbols": {symbol: {"name": symbol, "node_id": symbol, "kind": "function", "relpath": format!("{path}.py")}}})
            };
            serde_json::from_value(json!({
                "repo": "r", "episode": "e", "packages": [package("one"), package("two")],
                "modules": {"one": module("one", symbol), "two": module("two", "kept")},
            }))
            .unwrap()
        };
        let mut before = index("old");
        let kept = before.clone();
        let old = Surface::of(&mut before, &[]);
        assert_eq!(
            before, kept,
            "taking the surface leaves the index as it was"
        );
        assert!(old.rest.is_none());
        let new = Surface::of(&mut index("new"), &[]);
        let one = mentions(&["one"]);
        let two = mentions(&["two"]);
        assert_ne!(old.seen(&one), new.seen(&one));
        assert_eq!(old.seen(&two), new.seen(&two));
        assert!(old.seen(&two).is_some());
        assert_eq!(old.seen(&mentions(&["three"])), None);
        // A module below no root is seen by everyone.
        let mut stray = index("old");
        let module = stray.modules["one"].clone();
        stray.modules.insert("three".into(), module);
        assert!(
            Surface::of(&mut stray, &[])
                .seen(&mentions(&["three"]))
                .is_some()
        );
    }

    #[test]
    fn the_package_part_of_a_node_path() {
        assert_eq!(package_part("ui/button"), "ui");
        assert_eq!(package_part("@scope/ui/button"), "@scope/ui");
        assert_eq!(package_part("@scope"), "@scope");
        assert_eq!(package_part("alib.core"), "alib.core");
    }

    #[test]
    fn follow_skips_unreadable_first_repo_and_picks_readable_repo() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let ws = store.create_workspace("Followup").unwrap();
        let workspace = s(&ws, "id").to_string();
        let owner = s(&ws, "capability").to_string();
        let granted = store
            .grant(
                &workspace,
                &owner,
                &json!({"role":"reader","label":"limited"}),
            )
            .unwrap();
        let reader_id = s(&granted, "id").to_string();
        let reader_token = s(&granted, "capability").to_string();
        let _repo_a = s(
            &store
                .register(&workspace, &owner, &json!({"project_key":"ra","name":"ra"}))
                .unwrap(),
            "id",
        )
        .to_string();
        let _repo_b = s(
            &store
                .register(&workspace, &owner, &json!({"project_key":"rb","name":"rb"}))
                .unwrap(),
            "id",
        )
        .to_string();
        let ordered = store.workspace_projects(&workspace, &owner).unwrap();
        assert_eq!(ordered.len(), 2);
        let blocked = ordered[0].clone();
        let readable = ordered[1].clone();
        store
            .graph_access(
                &workspace,
                &owner,
                &json!({"repository_id":blocked,"credential_id":reader_id,"state":"revoked"}),
            )
            .unwrap();
        let principal = store
            .authorized_read(&workspace, &reader_token, "read", |_, p| Ok(p.clone()))
            .unwrap();
        let pass = Pass {
            store: &store,
            workspace: &workspace,
            principal: &principal.hash,
            held: &|_| Ok(()),
            on_read: &|_| Ok(()),
            incremental: true,
        };
        let queued = store.transaction(|db| pass.follow(db, &principal)).unwrap();
        assert!(queued.is_string(), "{queued}");
        assert!(store.lease_job_of_kind(&blocked, "link").unwrap().is_none());
        assert!(
            store
                .lease_job_of_kind(&readable, "link")
                .unwrap()
                .is_some()
        );
    }
}
