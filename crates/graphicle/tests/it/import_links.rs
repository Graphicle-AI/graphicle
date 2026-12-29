//! Import linking for a workspace of many projects: a pass relinks only what
//! a change can reach and leaves the rows of a full relink, one project per
//! transaction; a stopped pass continues; and the graph jobs can be left to
//! another process, with `sync --wait` to wait for them.
use graphicle_memory::text::sha256;
use graphicle_runtime::{
    db::{Connection, TransactionBehavior},
    graph_projection, import_links, jobs, model,
    serve_jobs::{self, ServeJobs},
    store::{Store, authorize_hash, rows, s},
    sync_wait,
};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;
use tempfile::TempDir;

const LINK_TABLES: &[&str] = &[
    "gf_cross_edges",
    "gf_cross_unresolved",
    "gf_cross_packages",
    "gf_cross_link_state",
];

type Files = BTreeMap<String, String>;

struct Fixture {
    dir: TempDir,
    store: Store,
    workspace: String,
    key: String,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let workspace = store.create_workspace("Many projects").unwrap();
        Self {
            store,
            workspace: s(&workspace, "id").to_string(),
            key: s(&workspace, "capability").to_string(),
            dir,
        }
    }
    fn principal(&self) -> String {
        sha256(self.key.as_bytes())
    }
    fn register(&self, name: &str) -> String {
        let project = self
            .store
            .register(
                &self.workspace,
                &self.key,
                &json!({"project_key": name, "name": name}),
            )
            .unwrap();
        s(&project, "id").to_string()
    }
    fn commit(&self, project: &str, files: &Files) {
        let args = |mut value: Value| {
            value["repository_id"] = json!(project);
            value
        };
        let state = self
            .store
            .project_status(&self.workspace, &self.key, &args(json!({})))
            .unwrap();
        let begin = self
            .store
            .sync_prepare(
                &self.workspace,
                &self.key,
                &args(json!({
                    "expected_snapshot": state["repository"]["snapshot"],
                    "manifest": files.iter().map(|(path, text)| json!({
                        "path": path, "sha256": sha256(text.as_bytes()), "bytes": text.len(),
                    })).collect::<Vec<_>>(),
                })),
            )
            .unwrap();
        if begin["replayed"] == true {
            return;
        }
        let missing = begin["missing"].as_array().unwrap();
        if !missing.is_empty() {
            self.store
                .sync_upload(
                    &self.workspace,
                    &self.key,
                    &args(json!({
                        "sync_id": begin["sync_id"],
                        "files": missing.iter().map(|path| json!({
                            "path": path, "content": files[path.as_str().unwrap()],
                        })).collect::<Vec<_>>(),
                    })),
                )
                .unwrap();
        }
        self.store
            .sync_commit(
                &self.workspace,
                &self.key,
                &args(json!({"sync_id": begin["sync_id"]})),
            )
            .unwrap();
    }
    /// Run the queued projections, then leave the `link` job they queued.
    fn project_all(&self) {
        while let Some(job) = self.store.lease_job_excluding(&["link"]).unwrap() {
            assert_eq!(job.kind, "project");
            let result = jobs::run_projection(&self.store, &job);
            assert!(result.is_ok(), "{result:?}");
            self.store.finish_job(&job, result).unwrap();
        }
    }
    /// Run the queued `link` jobs; their results.
    fn link_all(&self) -> Vec<Value> {
        let mut results = Vec::new();
        while let Some(job) = self.store.lease_job_excluding(&["project"]).unwrap() {
            assert_eq!(job.kind, "link");
            let result = jobs::run_link(&self.store, &job);
            results.push(result.as_ref().unwrap().clone());
            self.store.finish_job(&job, result).unwrap();
        }
        results
    }
    fn link(&self) -> Value {
        self.store.graph_link(&self.workspace, &self.key).unwrap()
    }
    fn link_full(&self) -> Value {
        self.store
            .graph_link_full(&self.workspace, &self.key)
            .unwrap()
    }
}

/// Every row of the link tables without row ids and times, sorted; `live`
/// leaves the closed rows out.
fn link_rows(db: &Connection, live: bool) -> Vec<String> {
    let mut out = Vec::new();
    for table in ["gf_cross_edges", "gf_cross_unresolved"] {
        let filter = if live {
            " WHERE valid_to_episode IS NULL"
        } else {
            ""
        };
        let mut statement = db
            .prepare(&format!("SELECT * FROM {table}{filter}"))
            .unwrap();
        let columns: Vec<String> = statement
            .column_names()
            .iter()
            .map(|name| name.to_string())
            .collect();
        let mut rows = statement.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            let mut fields = vec![table.to_string()];
            for (at, column) in columns.iter().enumerate() {
                if column == "id" || column == "created_at" {
                    continue;
                }
                let value: graphicle_runtime::db::types::Value = row.get(at).unwrap();
                fields.push(format!("{column}={value:?}"));
            }
            out.push(fields.join("|"));
        }
    }
    out.sort();
    out
}

/// Run `pass` over the link tables, read `rows` after it, and put the tables
/// back as they were.
fn aside(db: &Connection, clear: bool, pass: impl FnOnce(), live: bool) -> Vec<String> {
    for table in LINK_TABLES {
        db.execute_batch(&format!(
            "DROP TABLE IF EXISTS kept_{table}; CREATE TABLE kept_{table} AS SELECT * FROM {table};"
        ))
        .unwrap();
        if clear {
            db.execute_batch(&format!("DELETE FROM {table};")).unwrap();
        }
    }
    pass();
    let rows = link_rows(db, live);
    for table in LINK_TABLES {
        db.execute_batch(&format!(
            "DELETE FROM {table}; INSERT INTO {table} SELECT * FROM kept_{table}; DROP TABLE kept_{table};"
        ))
        .unwrap();
    }
    rows
}

fn ids(list: &Value) -> BTreeSet<String> {
    list.as_array()
        .into_iter()
        .flatten()
        .map(|id| id.as_str().unwrap().to_string())
        .collect()
}

// ---------------------------------------------------------------------------
// A workspace that changes at random

/// A repeatable source of choices (xorshift).
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % sides as u64) as usize
    }
}

/// Packages the projects may export; none is a prefix of another.
const PACKAGES: &[&str] = &["alfa", "bravo", "charlie", "delta", "echo", "foxtrot"];
const NAMES: &[&str] = &["load", "save", "find", "Store", "walk"];

/// A project as the test knows it: its files are written from it.
#[derive(Clone)]
struct Model {
    node: bool,
    package: &'static str,
    version: usize,
    names: BTreeSet<&'static str>,
    /// The name `__init__` or `index` passes on from `core`, which adds no
    /// node of its own to the graph.
    passed_on: Option<&'static str>,
    /// `(package, name)` of each import; an empty name imports the module.
    imports: BTreeSet<(&'static str, &'static str)>,
    /// Whether the manifest declares the imported packages, and from which
    /// version.
    declared: Option<usize>,
    comments: usize,
}

impl Model {
    fn new(dice: &mut Dice, package: &'static str, node: bool) -> Self {
        Self {
            node,
            package,
            version: 1,
            names: NAMES
                .iter()
                .copied()
                .filter(|_| dice.roll(2) == 0)
                .collect(),
            passed_on: None,
            imports: BTreeSet::new(),
            declared: Some(1),
            comments: 0,
        }
    }

    fn files(&self) -> Files {
        let mut files = Files::new();
        let needed: BTreeSet<&str> = self.imports.iter().map(|(package, _)| *package).collect();
        let comments: String = (0..self.comments)
            .map(|at| format!("{} remark {at}\n", if self.node { "//" } else { "#" }))
            .collect();
        if self.node {
            let mut manifest =
                json!({"name": self.package, "version": format!("{}.0.0", self.version)});
            if let Some(from) = self.declared {
                manifest["dependencies"] = json!(
                    needed
                        .iter()
                        .map(|package| (package.to_string(), format!("^{from}.0.0")))
                        .collect::<BTreeMap<_, _>>()
                );
            }
            files.insert("package.json".into(), manifest.to_string());
            let mut core = comments;
            for name in &self.names {
                core.push_str(&format!("export function {name}(x) {{ return x; }}\n"));
            }
            files.insert("core.js".into(), core);
            files.insert(
                "index.js".into(),
                self.passed_on.map_or(String::new(), |name| {
                    format!("export {{ {name} }} from './core';\n")
                }),
            );
            let mut app = String::new();
            for (at, (package, name)) in self.imports.iter().enumerate() {
                app.push_str(&match *name {
                    "" => format!("import * as m{at} from '{package}';\n"),
                    name => format!("import {{ {name} as n{at} }} from '{package}/core';\n"),
                });
            }
            app.push_str("export function main() { return 1; }\n");
            files.insert("app.js".into(), app);
        } else {
            let mut manifest = format!(
                "[project]\nname = \"{}\"\nversion = \"{}.0.0\"\n",
                self.package, self.version
            );
            if let Some(from) = self.declared {
                let needed: Vec<String> = needed
                    .iter()
                    .map(|package| format!("\"{package}>={from}.0\""))
                    .collect();
                manifest.push_str(&format!("dependencies = [{}]\n", needed.join(", ")));
            }
            files.insert("pyproject.toml".into(), manifest);
            let mut core = comments;
            for name in &self.names {
                core.push_str(&format!("def {name}(x):\n    return x\n\n"));
            }
            files.insert(format!("{}/core.py", self.package), core);
            files.insert(
                format!("{}/__init__.py", self.package),
                self.passed_on
                    .map_or(String::new(), |name| format!("from .core import {name}\n")),
            );
            let mut app = String::new();
            for (at, (package, name)) in self.imports.iter().enumerate() {
                app.push_str(&match *name {
                    "" => format!("import {package}\n"),
                    name if at % 2 == 0 => format!("from {package}.core import {name}\n"),
                    name => format!("from {package} import {name}\n"),
                });
            }
            app.push_str("\ndef main():\n    return 1\n");
            files.insert(format!("{}/app.py", self.package), app);
        }
        files
    }
}

/// One small change to a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Comment,
    Export,
    PassOn,
    Import,
    Version,
    Declare,
    Rename,
}

const CHANGES: &[Change] = &[
    Change::Comment,
    Change::Comment,
    Change::Export,
    Change::Export,
    Change::PassOn,
    Change::Import,
    Change::Import,
    Change::Version,
    Change::Declare,
    Change::Rename,
];

fn apply(dice: &mut Dice, model: &mut Model, change: Change) {
    match change {
        Change::Comment => model.comments += 1,
        Change::Export => {
            let name = NAMES[dice.roll(NAMES.len())];
            if !model.names.remove(name) {
                model.names.insert(name);
            }
        }
        Change::PassOn => {
            let name = NAMES[dice.roll(NAMES.len())];
            model.passed_on = (model.passed_on != Some(name)).then_some(name);
        }
        Change::Import => {
            let package = PACKAGES[dice.roll(PACKAGES.len())];
            let name = if dice.roll(4) == 0 {
                ""
            } else {
                NAMES[dice.roll(NAMES.len())]
            };
            if !model.imports.remove(&(package, name)) {
                model.imports.insert((package, name));
            }
        }
        Change::Version => model.version = 1 + model.version % 3,
        Change::Declare => {
            model.declared = match model.declared {
                None => Some(1),
                Some(1) => Some(2),
                Some(_) => None,
            }
        }
        // Another project may export the new name too: every import of it is
        // then ambiguous, until one of them moves on.
        Change::Rename => model.package = PACKAGES[dice.roll(PACKAGES.len())],
    }
}

/// Many small changes, one after another. After each, the pass must leave the
/// rows a full relink leaves from the same start, closed rows included, and
/// the live rows of a relink from nothing; and it may read again only the
/// changed projects and those that import a package they export or exported.
fn random_changes(seed: u64, steps: usize) {
    let f = Fixture::new();
    let db = f.store.connect().unwrap();
    let mut dice = Dice(seed);
    let mut projects: Vec<(String, Model)> = Vec::new();
    for (at, package) in PACKAGES.iter().enumerate().take(5) {
        let mut model = Model::new(&mut dice, package, at % 3 == 2);
        for _ in 0..3 {
            apply(&mut dice, &mut model, Change::Import);
        }
        let id = f.register(&format!("project-{at}"));
        f.commit(&id, &model.files());
        projects.push((id, model));
    }
    let (mut edges, mut unresolved, mut kept) = (0, 0, 0);
    for step in 0..steps {
        let mut changed: BTreeSet<String> = BTreeSet::new();
        let mut packages: BTreeSet<&str> = BTreeSet::new();
        let mut done = Vec::new();
        if step == steps / 2 {
            // A new project, exporting what others may already import.
            let model = Model::new(&mut dice, PACKAGES[5], false);
            let id = f.register("project-late");
            f.commit(&id, &model.files());
            packages.insert(model.package);
            changed.insert(id.clone());
            projects.push((id, model));
        } else if step > 0 {
            for _ in 0..1 + dice.roll(2) {
                let at = dice.roll(projects.len());
                let change = CHANGES[dice.roll(CHANGES.len())];
                let (id, model) = &mut projects[at];
                let before = model.package;
                apply(&mut dice, model, change);
                f.commit(id, &model.files());
                changed.insert(id.clone());
                if change != Change::Comment {
                    packages.extend([before, model.package]);
                }
                done.push((at, change));
            }
        }
        f.project_all();
        let context = format!("seed {seed}, step {step}: {done:?}");

        let full = aside(&db, false, || drop(f.link_full()), false);
        let anew = aside(&db, true, || drop(f.link_full()), true);
        let mut links = f.link_all();
        if links.is_empty() {
            // Nothing asked for a link: then nothing may be behind.
            links.push(f.link());
        }
        assert_eq!(
            link_rows(&db, false),
            full,
            "{context}: a full relink from the same start"
        );
        assert_eq!(
            link_rows(&db, true),
            anew,
            "{context}: a relink from nothing"
        );
        if step > 0 {
            let may: BTreeSet<String> = projects
                .iter()
                .filter(|(id, model)| {
                    changed.contains(id)
                        || model
                            .imports
                            .iter()
                            .any(|(package, _)| packages.contains(package))
                })
                .map(|(id, _)| id.clone())
                .collect();
            for link in &links {
                let relinked = ids(&link["relinked"]);
                assert!(
                    relinked.is_subset(&may),
                    "{context}: relinked {relinked:?}, may {may:?}"
                );
                kept += ids(&link["reused"]).len();
            }
        }
        let last = links.last().unwrap();
        edges += last["edges"].as_u64().unwrap();
        unresolved += last["unresolved"].as_u64().unwrap();
    }
    // The run linked, failed to link, and kept links: it tested something.
    assert!(
        edges > 0 && unresolved > 0 && kept > 0,
        "{edges} {unresolved} {kept}"
    );
}

#[test]
fn random_changes_leave_the_rows_of_a_full_relink_seed_1() {
    random_changes(0x9E37_79B9_7F4A_7C15, 40);
}

#[test]
fn random_changes_leave_the_rows_of_a_full_relink_seed_2() {
    random_changes(0xD1B5_4A32_D192_ED03, 40);
}

#[test]
fn random_changes_leave_the_rows_of_a_full_relink_seed_3() {
    random_changes(0x0123_4567_89AB_CDEF, 40);
}

// ---------------------------------------------------------------------------
// What each change relinks

fn python(package: &str, body: &str, needs: &[&str]) -> Files {
    let needs: Vec<String> = needs.iter().map(|name| format!("\"{name}\"")).collect();
    Files::from([
        (
            "pyproject.toml".to_string(),
            format!(
                "[project]\nname = \"{package}\"\nversion = \"1.0.0\"\ndependencies = [{}]\n",
                needs.join(", ")
            ),
        ),
        (format!("{package}/__init__.py"), String::new()),
        (format!("{package}/core.py"), body.to_string()),
    ])
}

/// `lib`, two projects that import it, one that imports `other`, and `other`.
struct Shared {
    f: Fixture,
    lib: String,
    users: [String; 2],
    other: String,
    apart: String,
}

fn shared() -> Shared {
    let f = Fixture::new();
    let lib = f.register("lib");
    let users = [f.register("one"), f.register("two")];
    let other = f.register("other");
    let apart = f.register("apart");
    f.commit(&lib, &python("lib", "def load():\n    return 1\n", &[]));
    for (id, name) in users.iter().zip(["one", "two"]) {
        // `missing` is declared and indexed nowhere: an unresolved import.
        f.commit(
            id,
            &python(
                name,
                "from lib.core import load\nimport missing\n\ndef run():\n    return load()\n",
                &["lib", "missing"],
            ),
        );
    }
    f.commit(&other, &python("other", "def walk():\n    return 1\n", &[]));
    f.commit(
        &apart,
        &python(
            "apart",
            "from other.core import walk\nimport absent\n\ndef run():\n    return walk()\n",
            &["other", "absent"],
        ),
    );
    f.project_all();
    let first = f.link_all();
    assert_eq!(first.len(), 1);
    assert_eq!(ids(&first[0]["relinked"]).len(), 5, "{}", first[0]);
    Shared {
        f,
        lib,
        users,
        other,
        apart,
    }
}

#[test]
fn a_changed_export_relinks_its_importers_and_a_comment_none_of_them() {
    let Shared {
        f,
        lib,
        users,
        other,
        apart,
    } = shared();
    let set = |ids: &[&String]| ids.iter().map(|id| id.to_string()).collect::<BTreeSet<_>>();
    let written = |project: &str| -> i64 {
        f.store
            .connect()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM gf_cross_unresolved WHERE source_repository_id=?",
                [project],
                |row| row.get(0),
            )
            .unwrap()
    };
    let apart_before = written(&apart);
    assert!(apart_before > 0);

    // A comment above the exported function moves it to another line. The
    // project itself is read, and no project that imports from it.
    f.commit(
        &lib,
        &python("lib", "# A remark.\n\ndef load():\n    return 1\n", &[]),
    );
    f.project_all();
    let links = f.link_all();
    assert_eq!(ids(&links[0]["relinked"]), set(&[&lib]), "{}", links[0]);
    assert_eq!(
        ids(&links[0]["reused"]),
        set(&[&users[0], &users[1], &other, &apart]),
        "{}",
        links[0]
    );

    // A new exported name: only the two importers are read again.
    f.commit(
        &lib,
        &python(
            "lib",
            "# A remark.\n\ndef load():\n    return 1\n\ndef save():\n    return 2\n",
            &[],
        ),
    );
    f.project_all();
    let links = f.link_all();
    assert_eq!(
        ids(&links[0]["relinked"]),
        set(&[&lib, &users[0], &users[1]]),
        "{}",
        links[0]
    );
    // The rows of a project that has nothing to do with `lib` were left
    // alone, its unresolved imports too.
    assert_eq!(written(&apart), apart_before);

    // `lib` goes back to files that were projected before. No projection
    // runs, and the links follow all the same.
    f.commit(&lib, &python("lib", "def load():\n    return 1\n", &[]));
    f.project_all();
    let links = f.link_all();
    assert_eq!(links.len(), 1, "the sync back queued a link job");
    let db = f.store.connect().unwrap();
    let rows = link_rows(&db, false);
    assert_eq!(aside(&db, false, || drop(f.link_full()), false), rows);
}

#[test]
fn a_project_that_starts_exporting_an_imported_package_relinks_its_importers() {
    let Shared { f, users, .. } = shared();
    let late = f.register("missing");
    f.commit(
        &late,
        &python("missing", "def find():\n    return 1\n", &[]),
    );
    f.project_all();
    let links = f.link_all();
    let expected: BTreeSet<String> = [&late, &users[0], &users[1]].into_iter().cloned().collect();
    assert_eq!(ids(&links[0]["relinked"]), expected, "{}", links[0]);
}

// ---------------------------------------------------------------------------
// One project per transaction

#[test]
fn a_stopped_link_continues_where_it_stopped() {
    let Shared { f, lib, users, .. } = shared();
    let db = f.store.connect().unwrap();
    f.commit(&lib, &python("lib", "def save():\n    return 1\n", &[]));
    f.project_all();
    let full = aside(&db, false, || drop(f.link_full()), false);

    // Each run may write twice: its first writes (the new index of `lib`, the
    // packages), then one more project than the run before it.
    let mut linked: Vec<BTreeSet<String>> = Vec::new();
    let summary = loop {
        let writes = Cell::new(0);
        let result = import_links::link(&f.store, &f.workspace, &f.principal(), &|_| {
            writes.set(writes.get() + 1);
            if writes.get() > 2 {
                return Err(graphicle_runtime::Error::conflict("stopped here"));
            }
            Ok(())
        });
        match result {
            Ok(summary) => break summary,
            Err(error) => assert_eq!(error.message, "stopped here"),
        }
        linked.push(
            users
                .iter()
                .filter(|id| linked_since(&db, id, &f, &lib))
                .cloned()
                .collect(),
        );
        assert!(linked.len() < 10, "the link never finished: {linked:?}");
    };
    let none = BTreeSet::new();
    let one = BTreeSet::from([users[0].clone()]);
    assert_eq!(linked, [none.clone(), none, one]);
    // The last run did only what was left.
    assert_eq!(
        ids(&summary["relinked"]),
        BTreeSet::from([users[1].clone()]),
        "{summary}"
    );
    assert_eq!(link_rows(&db, false), full);
}

/// Whether `project`'s stored link is one against `lib`'s current episode.
fn linked_since(db: &Connection, project: &str, f: &Fixture, lib: &str) -> bool {
    let current = f.store.graph_episodes(&f.workspace, &f.key, lib).unwrap();
    let edges: i64 = db
        .query_row(
            "SELECT count(*) FROM gf_cross_edges WHERE source_repository_id=? AND target_episode=? AND valid_to_episode IS NULL",
            [project, s(&current, "current_episode")],
            |row| row.get(0),
        )
        .unwrap();
    edges > 0
}

#[test]
fn a_job_that_lost_its_lease_writes_nothing_more() {
    let Shared { f, lib, .. } = shared();
    let db = f.store.connect().unwrap();
    f.commit(&lib, &python("lib", "def save():\n    return 1\n", &[]));
    f.project_all();
    let job = f
        .store
        .lease_job_excluding(&["project"])
        .unwrap()
        .expect("a link job");
    db.execute(
        "UPDATE am_jobs SET lease_token='taken-over' WHERE id=?",
        [&job.id],
    )
    .unwrap();
    let before = link_rows(&db, false);
    assert!(import_links::run(&f.store, &job).is_err());
    assert_eq!(link_rows(&db, false), before);
}

#[test]
fn a_link_renews_its_lease_with_every_project() {
    let Shared { f, lib, .. } = shared();
    let db = f.store.connect().unwrap();
    f.commit(&lib, &python("lib", "def save():\n    return 1\n", &[]));
    f.project_all();
    let job = f
        .store
        .lease_job_excluding(&["project"])
        .unwrap()
        .expect("a link job");
    let until = || -> String {
        db.query_row(
            "SELECT lease_until FROM am_jobs WHERE id=?",
            [&job.id],
            |row| row.get(0),
        )
        .unwrap()
    };
    let leased = until();
    import_links::run(&f.store, &job).unwrap();
    assert!(until() > leased);
}

/// `lib` changed and its `link` job is leased, as by a process that links;
/// then `apart` changed, and its own `link` job waits behind it.
fn one_behind_another() -> (Shared, jobs::Job) {
    let shared = shared();
    let f = &shared.f;
    f.commit(
        &shared.lib,
        &python("lib", "def save():\n    return 1\n", &[]),
    );
    f.project_all();
    let running = f
        .store
        .lease_job_excluding(&["project"])
        .unwrap()
        .expect("a link job");
    f.commit(
        &shared.apart,
        &python("apart", "def run():\n    return 2\n", &[]),
    );
    (shared, running)
}

fn link_states(f: &Fixture) -> Vec<String> {
    let db = f.store.connect().unwrap();
    let mut states: Vec<String> = db
        .prepare("SELECT state FROM am_jobs WHERE kind='link' AND state<>'complete'")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    states.sort();
    states
}

fn kinds(ran: &[Value]) -> Vec<&str> {
    ran.iter().map(|job| s(job, "kind")).collect()
}

#[test]
fn one_link_job_of_a_workspace_runs_at_a_time_and_other_workspaces_go_on() {
    let (Shared { f, apart, .. }, running) = one_behind_another();
    f.project_all();
    assert_eq!(link_states(&f), ["queued", "running"]);
    // No way to take a job offers the waiting one.
    assert!(f.store.lease_job().unwrap().is_none());
    assert!(f.store.peek_ready_kind().unwrap().is_none());
    assert!(f.store.lease_job_of_kind(&apart, "link").unwrap().is_none());

    let elsewhere = f.store.create_workspace("Elsewhere").unwrap();
    let elsewhere = Fixture {
        dir: TempDir::new().unwrap(),
        store: f.store.clone(),
        workspace: s(&elsewhere, "id").to_string(),
        key: s(&elsewhere, "capability").to_string(),
    };
    let lib = elsewhere.register("lib");
    elsewhere.commit(&lib, &python("lib", "def load():\n    return 1\n", &[]));
    elsewhere.project_all();
    assert_eq!(
        f.store.peek_ready_kind().unwrap().as_deref(),
        Some("link"),
        "a worker finds the other workspace's job behind the waiting one"
    );
    let other = f.store.lease_job().unwrap().expect("its link job");
    assert_eq!(
        (other.kind.as_str(), other.workspace.as_str()),
        ("link", elsewhere.workspace.as_str())
    );
    let result = jobs::run_link(&f.store, &other);
    f.store.finish_job(&other, result).unwrap();

    let result = jobs::run_link(&f.store, &running);
    f.store.finish_job(&running, result).unwrap();
    let next = f.store.lease_job().unwrap().expect("the job that waited");
    assert_eq!(next.repository, apart);
}

/// A drain that finds a link running whose process lives leaves its own to
/// that process, which takes it when it has finished.
#[test]
fn a_drain_leaves_its_link_to_a_process_that_is_linking() {
    let (Shared { f, apart, .. }, running) = one_behind_another();
    let began = std::time::Instant::now();
    let ran = jobs::with_lease_heartbeat(&f.store, &running, Duration::from_millis(500), || {
        jobs::drain_projection(&f.store, &apart).unwrap()
    });
    assert_eq!(kinds(&ran), ["project"], "{ran:?}");
    assert!(
        began.elapsed() < Duration::from_secs(60),
        "it needs a sign of life, not the end of the link: {:?}",
        began.elapsed()
    );
    assert_eq!(link_states(&f), ["queued", "running"]);

    let result = jobs::run_link(&f.store, &running);
    f.store.finish_job(&running, result).unwrap();
    assert_eq!(f.link_all().len(), 1);
    assert!(link_states(&f).is_empty(), "{:?}", link_states(&f));
    assert!(state_of(&f, &f.key).finished);
}

/// The lease of a process that died is waited out, not taken for a process
/// that links: this drain may be the only one there is.
#[test]
fn a_drain_links_when_the_lease_of_a_dead_process_has_ended() {
    let (Shared { f, apart, .. }, dead) = one_behind_another();
    let until = (chrono::Utc::now() + chrono::Duration::seconds(5))
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    f.store
        .connect()
        .unwrap()
        .execute(
            "UPDATE am_jobs SET lease_until=? WHERE id=?",
            [&until, &dead.id],
        )
        .unwrap();
    let ran = jobs::drain_projection(&f.store, &apart).unwrap();
    assert!(graphicle_runtime::now() > until);
    // Its own job, then the one whose process died.
    assert_eq!(kinds(&ran), ["project", "link", "link"], "{ran:?}");
    assert!(ran.iter().all(|job| job["ok"] == true), "{ran:?}");
    assert!(link_states(&f).is_empty(), "{:?}", link_states(&f));
    assert!(state_of(&f, &f.key).finished);
}

#[test]
fn a_project_that_moves_on_during_the_link_is_left_to_the_next_job() {
    let Shared {
        f,
        lib,
        users,
        other,
        apart,
    } = shared();
    let db = f.store.connect().unwrap();
    let heads = |project: &str| -> Vec<(String, String)> {
        db.prepare("SELECT path,sha256 FROM repo_heads WHERE repository_id=? ORDER BY path")
            .unwrap()
            .query_map([project], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let first = heads(&lib);
    f.commit(&lib, &python("lib", "def save():\n    return 1\n", &[]));
    f.project_all();
    while let Some(job) = f.store.lease_job_excluding(&["project"]).unwrap() {
        // The job goes unused: the pass below stands for it.
        f.store.finish_job(&job, Ok(json!({}))).unwrap();
    }

    // Before the pass writes its first project, `lib` is back at the files it
    // had, whose episode is recorded.
    let moved = Cell::new(false);
    let writes = Cell::new(0);
    let summary = import_links::link(&f.store, &f.workspace, &f.principal(), &|db| {
        writes.set(writes.get() + 1);
        // The index of `lib` and the packages are written first.
        if writes.get() == 3 && !moved.replace(true) {
            for (path, sha) in &first {
                db.execute(
                    "UPDATE repo_heads SET sha256=? WHERE repository_id=? AND path=?",
                    [sha, &lib, path],
                )?;
            }
            db.execute(
                "UPDATE repo_projects SET generation=generation+1 WHERE id=?",
                [&lib],
            )?;
        }
        Ok(())
    })
    .unwrap();
    assert!(moved.get(), "{summary}");
    let changed = ids(&summary["changed_during_run"]);
    assert!(
        changed.contains(&users[0]) && changed.contains(&users[1]) && changed.contains(&lib),
        "{summary}"
    );
    assert!(
        !changed.contains(&other) && !changed.contains(&apart),
        "{summary}"
    );
    assert!(summary["followed_by"].is_string(), "{summary}");
    // The job it queued links them at the episode `lib` has now.
    let links = f.link_all();
    assert_eq!(links.len(), 1);
    assert!(links[0].get("changed_during_run").is_none(), "{}", links[0]);
    let rows = link_rows(&db, true);
    assert_eq!(aside(&db, true, || drop(f.link_full()), true), rows);
}

/// A project is linked again at the same episode after an update, and the
/// resolver may then tell its unresolved imports otherwise. The rows of the
/// earlier release must not stay beside the same edges.
#[test]
fn unresolved_imports_told_otherwise_replace_the_stored_ones() {
    let Shared { f, lib, users, .. } = shared();
    let db = f.store.connect().unwrap();
    let told = link_rows(&db, true);
    let update = || {
        db.execute(
            "UPDATE gf_cross_link_state SET format='xrepo-link-1/0.1.28'",
            [],
        )
        .unwrap();
    };
    // Equal ones are not written again.
    let all = link_rows(&db, false);
    update();
    f.link();
    assert_eq!(link_rows(&db, false), all);

    // Another reason; other candidates, and one import more; and imports of
    // a project that has none.
    db.execute(
        "UPDATE gf_cross_unresolved SET reason='told_before' WHERE source_repository_id=?",
        [&users[0]],
    )
    .unwrap();
    db.execute(
        "UPDATE gf_cross_unresolved SET candidates='[\"before\"]' WHERE source_repository_id=?",
        [&users[1]],
    )
    .unwrap();
    const COLUMNS: &str = "source_node_id,source_stable_id,relpath,line,module_path,symbol,package,reason,candidates,\
         exporter_episodes,version_constraint,exporter_version,created_at,workspace_id";
    for into in [&users[1], &lib] {
        db.execute(
            &format!(
                "INSERT INTO gf_cross_unresolved(source_repository_id,source_episode,{COLUMNS}) \
                 SELECT s.repository_id,s.episode,{theirs} FROM gf_cross_unresolved u JOIN gf_cross_link_state s ON s.repository_id=?1 \
                 WHERE u.source_repository_id=?2 AND u.valid_to_episode IS NULL LIMIT 1",
                theirs = COLUMNS
                    .split(',')
                    .map(|column| format!("u.{}", column.trim()))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            [into, &users[0]],
        )
        .unwrap();
    }
    assert_eq!(link_rows(&db, true).len(), told.len() + 2);
    update();
    f.link();
    assert_eq!(link_rows(&db, true), told);
    assert!(state_of(&f, &f.key).finished);
}

// ---------------------------------------------------------------------------
// The workspace changes under a pass, and another pass has read the change

/// Take `project` out of the workspace, and put it back: a pass that begins in
/// between reads the workspace as it was before the project came, while the
/// rows are those of a pass that has linked it.
struct Hidden<'a> {
    workspace: &'a str,
    project: &'a str,
}

impl<'a> Hidden<'a> {
    fn new(f: &'a Fixture, project: &'a str) -> Self {
        let elsewhere = f.store.create_workspace("Elsewhere").unwrap();
        let hidden = Self {
            workspace: &f.workspace,
            project,
        };
        hidden
            .move_to(&f.store.connect().unwrap(), s(&elsewhere, "id"))
            .unwrap();
        hidden
    }
    fn move_to(&self, db: &Connection, workspace: &str) -> graphicle_runtime::Result<()> {
        db.execute(
            "UPDATE repo_projects SET workspace_id=? WHERE id=?",
            [workspace, self.project],
        )?;
        Ok(())
    }
    fn back(&self, db: &Connection) -> graphicle_runtime::Result<()> {
        self.move_to(db, self.workspace)
    }
}

/// Run a pass, with `change` in the transaction of its write number `at`,
/// before that writes.
fn link_with_change(
    f: &Fixture,
    at: usize,
    change: &dyn Fn(&Connection) -> graphicle_runtime::Result<()>,
) -> Value {
    let writes = Cell::new(0);
    let summary = import_links::link(&f.store, &f.workspace, &f.principal(), &|db| {
        writes.set(writes.get() + 1);
        if writes.get() == at {
            change(db)?;
        }
        Ok(())
    })
    .unwrap();
    assert!(writes.get() >= at, "{} writes: {summary}", writes.get());
    summary
}

/// Keep the files `project` has now in a table `name`.
fn keep_files(db: &Connection, project: &str, name: &str) {
    db.execute_batch(&format!(
        "CREATE TABLE {name} AS SELECT * FROM repo_heads WHERE repository_id='{project}';"
    ))
    .unwrap();
}

/// Put `project` at the files kept as `name`, as a sync does.
fn put_files(db: &Connection, project: &str, name: &str) -> graphicle_runtime::Result<()> {
    db.execute("DELETE FROM repo_heads WHERE repository_id=?", [project])?;
    db.execute(&format!("INSERT INTO repo_heads SELECT * FROM {name}"), [])?;
    db.execute(
        "UPDATE repo_projects SET generation=generation+1 WHERE id=?",
        [project],
    )?;
    Ok(())
}

#[test]
fn a_project_that_comes_in_under_a_pass_keeps_the_links_into_it() {
    let f = Fixture::new();
    let other = f.register("other");
    f.commit(&other, &python("other", "def walk():\n    return 1\n", &[]));
    let user = f.register("user");
    f.commit(
        &user,
        &python(
            "user",
            "from late.core import load\n\ndef run():\n    return load()\n",
            &["late"],
        ),
    );
    let late = f.register("late");
    f.commit(&late, &python("late", "def load():\n    return 1\n", &[]));
    f.project_all();
    f.link_all();
    let db = f.store.connect().unwrap();
    let linked = link_rows(&db, true);
    assert!(linked.iter().any(|row| row.contains(late.as_str())));

    // The packages are written first, then `user`, which finds no `late`.
    let hidden = Hidden::new(&f, &late);
    let summary = link_with_change(&f, 2, &|db| hidden.back(db));
    assert_eq!(link_rows(&db, true), linked, "{summary}");
    assert_eq!(
        ids(&summary["changed_during_run"]),
        BTreeSet::from([user]),
        "{summary}"
    );
    assert!(summary["followed_by"].is_string(), "{summary}");
    assert_eq!(f.link_all().len(), 1);
    assert_eq!(link_rows(&db, true), linked);
    assert!(state_of(&f, &f.key).finished);
}

#[test]
fn a_project_nested_in_another_under_a_pass_keeps_what_it_owns() {
    let f = Fixture::new();
    let db = f.store.connect().unwrap();
    let sub = python("sublib", "def load():\n    return 1\n", &[]);
    let mono = f.register("mono");
    let mut files = python("mono", "def walk():\n    return 1\n", &[]);
    files.extend(
        sub.iter()
            .map(|(path, text)| (format!("sub/{path}"), text.clone())),
    );
    f.commit(&mono, &files);
    let user = f.register("user");
    f.commit(
        &user,
        &python(
            "user",
            "from sublib.core import load\n\ndef run():\n    return load()\n",
            &["sublib"],
        ),
    );
    let nested = f.register("nested");
    f.commit(&nested, &sub);
    for (project, path) in [(&mono, "/work/mono"), (&nested, "/work/mono/sub")] {
        db.execute(
            "INSERT INTO repo_folders(workspace_id,folder_key,repository_id,path,created_at,updated_at) VALUES(?,?,?,?,?,?)",
            [
                f.workspace.as_str(),
                path,
                project.as_str(),
                path,
                "2026-01-01",
                "2026-01-01",
            ],
        )
        .unwrap();
    }
    f.project_all();
    f.link_all();
    let linked = link_rows(&db, true);
    assert!(
        linked
            .iter()
            .any(|row| row.starts_with("gf_cross_edges") && row.contains(nested.as_str())),
        "{linked:?}"
    );
    assert!(state_of(&f, &f.key).finished);

    // `mono` exports its whole tree again: that is written first.
    let hidden = Hidden::new(&f, &nested);
    let summary = link_with_change(&f, 1, &|db| hidden.back(db));
    assert_eq!(link_rows(&db, true), linked, "{summary}");
    assert!(summary["followed_by"].is_string(), "{summary}");
    assert_eq!(f.link_all().len(), 1);
    assert_eq!(link_rows(&db, true), linked);
    assert!(state_of(&f, &f.key).finished);
}

/// A pass that read `lib` before it changed is overtaken by one that linked
/// the change, and stops after its first write.
#[test]
fn an_older_pass_does_not_put_back_an_older_index() {
    let Shared { f, lib, .. } = shared();
    let db = f.store.connect().unwrap();
    keep_files(&db, &lib, "files_before");
    f.commit(&lib, &python("lib", "def save():\n    return 1\n", &[]));
    f.project_all();
    f.link_all();
    keep_files(&db, &lib, "files_after");
    let stored = || -> (String, String) {
        db.query_row(
            "SELECT episode,export_index FROM gf_cross_link_state WHERE repository_id=?",
            [&lib],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    };
    let (after, rows) = (stored(), link_rows(&db, true));

    put_files(&db, &lib, "files_before").unwrap();
    let writes = Cell::new(0);
    let stopped = import_links::link(&f.store, &f.workspace, &f.principal(), &|db| {
        writes.set(writes.get() + 1);
        if writes.get() > 1 {
            return Err(graphicle_runtime::Error::conflict("stopped here"));
        }
        put_files(db, &lib, "files_after")
    });
    assert_eq!(stopped.unwrap_err().message, "stopped here");
    assert_eq!(stored(), after);
    assert_eq!(link_states(&f), ["queued"], "what it left is read again");
    f.link_all();
    assert_eq!((stored(), link_rows(&db, true)), (after, rows));
    assert!(state_of(&f, &f.key).finished);
}

/// A sync goes back to earlier files while the `link` job of the change runs:
/// the links stored still are those of the earlier files, but the job may be
/// about to store the others.
#[test]
fn a_sync_back_while_a_link_runs_is_linked_after_it() {
    let Shared { f, lib, .. } = shared();
    let db = f.store.connect().unwrap();
    let before = link_rows(&db, true);
    f.commit(&lib, &python("lib", "def save():\n    return 1\n", &[]));
    f.project_all();
    let running = f
        .store
        .lease_job_excluding(&["project"])
        .unwrap()
        .expect("a link job");
    f.commit(&lib, &python("lib", "def load():\n    return 1\n", &[]));
    assert_eq!(link_states(&f), ["queued", "running"]);
    let result = jobs::run_link(&f.store, &running);
    f.store.finish_job(&running, result).unwrap();
    f.link_all();
    assert_eq!(link_rows(&db, true), before);
    assert!(state_of(&f, &f.key).finished);
}

/// The same under a pass that ends early: the change makes a pull request's
/// copy superfluous, and then one project alone has nothing to link.
#[test]
fn a_sync_back_under_a_pass_keeps_the_links_into_a_copy() {
    let f = Fixture::new();
    let db = f.store.connect().unwrap();
    let app = f.register("app");
    f.commit(
        &app,
        &python(
            "app",
            "from tools.core import load\n\ndef run():\n    return load()\n",
            &["tools"],
        ),
    );
    let copy = f.register("copy");
    let tools = python("tools", "def load():\n    return 1\n", &[]);
    f.commit(&copy, &tools);
    f.store
        .mark_pr_scratch(&f.workspace, &f.key, &copy)
        .unwrap();
    f.project_all();
    f.link_all();
    let linked = link_rows(&db, true);
    assert!(linked.iter().any(|row| row.contains(copy.as_str())));
    keep_files(&db, &app, "files_before");
    let episode = f
        .store
        .read(|db| graph_projection::current_episode(db, &app))
        .unwrap();

    // Now the project itself is `tools`.
    f.commit(&app, &tools);
    f.project_all();
    let running = f
        .store
        .lease_job_excluding(&["project"])
        .unwrap()
        .expect("a link job");
    let summary = link_with_change(&f, 1, &|db| {
        put_files(db, &app, "files_before")?;
        let p = authorize_hash(db, &f.workspace, &f.principal(), "read")?;
        import_links::enqueue_when_behind(db, &app, &p, &episode)?;
        Ok(())
    });
    assert_eq!(link_rows(&db, true), linked, "{summary}");
    f.store.finish_job(&running, Ok(json!({}))).unwrap();
    assert_eq!(f.link_all().len(), 1, "{summary}");
    assert_eq!(link_rows(&db, true), linked);
}

/// Random changes while other passes run beside the jobs, as `graph.link`
/// does: once the jobs are done, the rows are those of a relink from nothing.
fn random_changes_beside_other_passes(seed: u64, steps: usize) {
    let f = Fixture::new();
    let db = f.store.connect().unwrap();
    let mut dice = Dice(seed);
    let mut projects: Vec<(String, Model)> = Vec::new();
    let mut passes = 0;
    for step in 0..steps {
        let comes = step % 3 == 0 && projects.len() < PACKAGES.len();
        let pause = Duration::from_millis(dice.roll(60) as u64);
        std::thread::scope(|scope| {
            let beside = scope.spawn(|| {
                std::thread::sleep(pause);
                (0..3)
                    .filter(|_| f.store.graph_link(&f.workspace, &f.key).is_ok())
                    .count()
            });
            if comes {
                let at = projects.len();
                let mut model = Model::new(&mut dice, PACKAGES[at], at % 3 == 2);
                for _ in 0..4 {
                    apply(&mut dice, &mut model, Change::Import);
                }
                let id = f.register(&format!("project-{at}"));
                f.commit(&id, &model.files());
                projects.push((id, model));
            }
            for _ in 0..1 + dice.roll(2) {
                let at = dice.roll(projects.len());
                let (id, model) = &mut projects[at];
                let before = model.clone();
                let change = CHANGES[dice.roll(CHANGES.len())];
                apply(&mut dice, model, change);
                f.commit(id, &model.files());
                f.project_all();
                if dice.roll(3) == 0 {
                    // Back again: no graph is built for that.
                    *model = before;
                    f.commit(id, &model.files());
                }
            }
            f.project_all();
            f.link_all();
            passes += beside.join().unwrap();
        });
        f.link_all();
        let rows = link_rows(&db, true);
        assert_eq!(
            rows,
            aside(&db, true, || drop(f.link_full()), true),
            "seed {seed}, step {step}"
        );
        let state = state_of(&f, &f.key);
        assert!(state.finished, "seed {seed}, step {step}: {state:?}");
    }
    assert!(passes > steps, "{passes} passes ran beside the jobs");
}

#[test]
fn random_changes_beside_other_passes_leave_the_rows_of_a_relink_seed_1() {
    random_changes_beside_other_passes(0x9E37_79B9_7F4A_7C15, 24);
}

#[test]
fn random_changes_beside_other_passes_leave_the_rows_of_a_relink_seed_2() {
    random_changes_beside_other_passes(0xD1B5_4A32_D192_ED03, 24);
}

#[test]
fn a_restricted_reader_stores_nothing() {
    let Shared { f, lib, .. } = shared();
    let reader = f
        .store
        .grant(
            &f.workspace,
            &f.key,
            &json!({"role": "reader", "label": "restricted"}),
        )
        .unwrap();
    f.store
        .graph_access(
            &f.workspace,
            &f.key,
            &json!({"repository_id": lib, "credential_id": reader["id"], "state": "revoked"}),
        )
        .unwrap();
    let db = f.store.connect().unwrap();
    let before = link_rows(&db, false);
    let summary = f
        .store
        .graph_link(&f.workspace, s(&reader, "capability"))
        .unwrap();
    assert_eq!(summary["persisted"], false, "{summary}");
    assert_eq!(summary["hidden_repositories"], 1, "{summary}");
    assert_eq!(summary["pairs"], json!([]), "{summary}");
    assert!(!summary.to_string().contains(&lib), "{summary}");
    assert_eq!(link_rows(&db, false), before);
}

/// A key that may read every project but not collect links the imports and
/// gets their result, which says that the documents were left out.
#[test]
fn a_reader_links_the_imports_without_the_documents() {
    let Shared { f, .. } = shared();
    let reader = f
        .store
        .grant(
            &f.workspace,
            &f.key,
            &json!({"role": "reader", "label": "reader"}),
        )
        .unwrap();
    let db = f.store.connect().unwrap();
    let linked = link_rows(&db, true).len();
    assert!(linked > 0);
    for table in ["gf_cross_edges", "gf_cross_unresolved"] {
        db.execute(&format!("DELETE FROM {table}"), []).unwrap();
    }
    let summary = f
        .store
        .graph_link_full(&f.workspace, s(&reader, "capability"))
        .unwrap();
    assert_eq!(summary["persisted"], true, "{summary}");
    assert_eq!(
        summary["documents"],
        json!({"persisted": false, "skipped": "collect_permission"}),
        "{summary}"
    );
    assert_eq!(link_rows(&db, true).len(), linked);
    let owner = f.store.graph_link(&f.workspace, &f.key).unwrap();
    assert!(owner["documents"]["relinked"].is_number(), "{owner}");
}

// ---------------------------------------------------------------------------
// Between the projects of a link that is not finished

fn with_page(mut files: Files, text: &str) -> Files {
    files.insert("README.md".into(), text.to_string());
    files
}

/// `lib` has moved its function to other lines, and the link of it stopped
/// after `one`: `one` is linked at the new files, `two` is not. `apart` imports
/// nothing.
struct Half {
    f: Fixture,
    lib: String,
    one: String,
    two: String,
}

const USER: &str = "from lib.core import load\nimport missing\n\ndef run():\n    return load()\n";

fn half_linked() -> Half {
    let f = Fixture::new();
    let page = "# Notes\n\nThe rows come from `lib.core.load`.\n";
    let project = |name: &str, body: &str, needs: &[&str]| -> String {
        let id = f.register(name);
        f.commit(&id, &with_page(python(name, body, needs), page));
        id
    };
    let lib = project("lib", "def load():\n    return 1\n", &[]);
    let one = project("one", USER, &["lib", "missing"]);
    let two = project("two", USER, &["lib", "missing"]);
    project("apart", "def walk():\n    return 1\n", &[]);
    f.project_all();
    f.link_all();
    assert!(state_of(&f, &f.key).finished);
    f.commit(
        &lib,
        &with_page(
            python(
                "lib",
                "# Moved down.\n\ndef save():\n    return 2\n\ndef load():\n    return 1\n",
                &[],
            ),
            page,
        ),
    );
    f.project_all();
    // The index of `lib`, the packages, `lib` and `one`.
    let writes = Cell::new(0);
    let stopped = import_links::link(&f.store, &f.workspace, &f.principal(), &|_| {
        writes.set(writes.get() + 1);
        if writes.get() > 4 {
            return Err(graphicle_runtime::Error::conflict("stopped here"));
        }
        Ok(())
    });
    assert_eq!(stopped.unwrap_err().message, "stopped here");
    let db = f.store.connect().unwrap();
    assert!(linked_since(&db, &one, &f, &lib), "`one` was finished");
    assert!(!linked_since(&db, &two, &f, &lib), "`two` was not");
    Half { f, lib, one, two }
}

fn state_of(f: &Fixture, key: &str) -> import_links::Linking {
    f.store
        .authorized_read(&f.workspace, key, "read", |db, p| {
            import_links::linking(db, p)
        })
        .unwrap()
}

fn behind(state: &import_links::Linking) -> Vec<&str> {
    state.behind.iter().map(|one| one.name.as_str()).collect()
}

/// Every citation in `reply` (an object with a file and the sha256 of its
/// bytes) names bytes a project of the workspace has now. How many there are.
fn citations(db: &Connection, reply: &Value) -> usize {
    match reply {
        Value::Array(items) => items.iter().map(|item| citations(db, item)).sum(),
        Value::Object(fields) => {
            let below: usize = fields.values().map(|value| citations(db, value)).sum();
            let file = ["path", "relpath", "file", "id", "source_id", "document_id"]
                .iter()
                .find_map(|key| fields.get(*key).and_then(Value::as_str));
            let (Some(file), Some(sha)) = (file, fields.get("sha256").and_then(Value::as_str))
            else {
                return below;
            };
            let path = file.strip_prefix("file:").unwrap_or(file);
            let held: i64 = db
                .query_row(
                    "SELECT count(*) FROM repo_heads WHERE path=? AND sha256=?",
                    [path, sha],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(
                held > 0,
                "{path} is cited at {sha}, which no project has now"
            );
            below + 1
        }
        _ => 0,
    }
}

/// `tools/call` over the server's HTTP route for `project`.
async fn tool(f: &Fixture, project: &str, name: &str, arguments: Value) -> Value {
    use tower::ServiceExt;
    let app = graphicle_runtime::api::App::new(
        f.store.clone(),
        model::Config::default(),
        vec!["localhost".into()],
    )
    .unwrap();
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/mcp/{}/{project}", f.workspace))
        .header("authorization", format!("Bearer {}", f.key))
        .header("host", "localhost")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": name, "arguments": arguments}})
            .to_string(),
        ))
        .unwrap();
    let response = graphicle_runtime::api::router(app)
        .oneshot(request)
        .await
        .unwrap();
    assert!(
        response.status().is_success(),
        "{name}: {}",
        response.status()
    );
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let reply: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(reply["result"]["isError"], false, "{name}: {reply}");
    reply["result"].clone()
}

/// Every kind of answer that follows links, for a project the link finished
/// and one it did not. None fails, and none cites bytes that are not there:
/// where the link still names the earlier files, the reader leaves it out.
#[tokio::test]
async fn answers_between_linked_and_unlinked_projects_cite_only_current_bytes() {
    let Half { f, lib, one, two } = half_linked();
    let db = f.store.connect().unwrap();
    let mut cited = 0;
    for project in [&one, &two] {
        let packet = f
            .store
            .project_context(
                &f.workspace,
                &f.key,
                &json!({"question": "Where does run get its rows from load?",
                    "scope": "workspace", "repository_id": project, "doc_links": true}),
            )
            .unwrap();
        let step = &packet["workspace"]["cross_repo"];
        assert!(step["edges_read"].as_u64().unwrap() > 0, "{step}");
        cited += citations(&db, &packet);
        for (tool_name, of, label) in [
            ("get_node", &lib, "load"),
            ("get_node", project, "run"),
            ("get_neighbors", project, "run"),
        ] {
            let node = tool(&f, of, tool_name, json!({"label": label})).await;
            cited += citations(&db, &node["structuredContent"]);
        }
        let edges = f
            .store
            .graph_cross_edges(&f.workspace, &f.key, project)
            .unwrap();
        for edge in edges["outgoing"].as_array().unwrap() {
            // Each end names the episode it was linked at, and that episode
            // still says which bytes it means.
            let heads = graphicle_runtime::graph_projection::stored_episode_heads(
                &db,
                s(edge, "target_repository_id"),
                s(edge, "target_episode"),
            )
            .unwrap();
            assert!(heads.unwrap().contains_key("lib/core.py"), "{edge}");
        }
        assert_eq!(edges["outgoing"].as_array().unwrap().len(), 1, "{edges}");
        let page = graphicle_runtime::doc_links::read(
            &f.store,
            &f.workspace,
            &f.key,
            &json!({"repository_id": project, "document_id": "file:README.md"}),
        )
        .unwrap();
        assert_eq!(page["mentions"].as_array().unwrap().len(), 1, "{page}");
        assert_eq!(page["mentions"][0]["state"], "linked", "{page}");
    }
    assert!(cited > 0, "something was cited");
}

#[test]
fn a_project_is_removed_and_another_synced_between_two_halves_of_a_link() {
    for remove_finished in [true, false] {
        let Half {
            f, lib, one, two, ..
        } = half_linked();
        let (gone, kept) = if remove_finished {
            (&one, &two)
        } else {
            (&two, &one)
        };
        let status = f
            .store
            .project_status(&f.workspace, &f.key, &json!({"repository_id": gone}))
            .unwrap();
        f.store
            .maintain(
                &f.workspace,
                &f.key,
                "project.delete",
                &json!({"repository_id": gone, "expected_snapshot": status["repository"]["snapshot"]}),
            )
            .unwrap();
        f.commit(
            kept,
            &python(
                "kept",
                "from lib.core import load, save\n\ndef run():\n    return load() + save()\n",
                &["lib"],
            ),
        );
        f.project_all();
        assert!(!state_of(&f, &f.key).finished);
        // The project that was removed may have owned the waiting job.
        let mut last = f.link_all();
        if last.is_empty() {
            last.push(f.link());
        }
        let db = f.store.connect().unwrap();
        let rows = link_rows(&db, true);
        assert!(!rows.is_empty() && rows.iter().all(|row| !row.contains(gone.as_str())));
        assert!(linked_since(&db, kept, &f, &lib));
        // A link that was never stopped, from nothing.
        assert_eq!(aside(&db, true, || drop(f.link_full()), true), rows);
        let state = state_of(&f, &f.key);
        assert!(state.finished, "{state:?} {last:?}");
    }
}

#[test]
fn a_program_can_ask_whether_linking_is_finished() {
    let Half { f, lib, one, two } = half_linked();
    let state = state_of(&f, &f.key);
    assert!(state.started && !state.finished);
    assert_eq!(behind(&state), ["two"]);

    // A key that may read two projects learns that linking is not finished,
    // and nothing of the project that is behind.
    let granted = f
        .store
        .grant(
            &f.workspace,
            &f.key,
            &json!({"role": "reader", "label": "limited"}),
        )
        .unwrap();
    f.store
        .graph_access(
            &f.workspace,
            &f.key,
            &json!({"repository_id": two, "credential_id": granted["id"], "state": "revoked"}),
        )
        .unwrap();
    let limited = state_of(&f, s(&granted, "capability"));
    assert!(!limited.finished);
    let told = serde_json::to_string(&limited).unwrap();
    assert_eq!(told, r#"{"finished":false,"started":true,"behind":[]}"#);
    // Reading one project only.
    for hidden in [&lib, &one] {
        f.store
            .graph_access(
                &f.workspace,
                &f.key,
                &json!({"repository_id": hidden, "credential_id": granted["id"], "state": "revoked"}),
            )
            .unwrap();
    }
    assert_eq!(state_of(&f, s(&granted, "capability")), limited);

    // The rest is done, but a job still waits: then it runs.
    f.link();
    let state = state_of(&f, &f.key);
    assert!(!state.finished && state.behind.is_empty(), "{state:?}");
    f.link_all();
    assert!(state_of(&f, &f.key).finished);
    // Files whose graph is still to be built are ahead of the links.
    f.commit(&one, &python("one", "def run():\n    return 2\n", &[]));
    assert_eq!(behind(&state_of(&f, &f.key)), ["one"]);
}

/// A `link` job that ran for a key that may not read every project stored
/// nothing: the workspace is not linked because it is complete.
#[test]
fn a_link_job_of_a_restricted_key_does_not_finish_the_links() {
    let f = Fixture::new();
    let [lib, one, hidden] = ["lib", "one", "hidden"].map(|name| f.register(name));
    f.commit(&lib, &python("lib", "def load():\n    return 1\n", &[]));
    f.commit(
        &one,
        &python(
            "one",
            "from lib.core import load\n\ndef run():\n    return load()\n",
            &["lib"],
        ),
    );
    f.commit(
        &hidden,
        &python("hidden", "def walk():\n    return 1\n", &[]),
    );
    let reader = f
        .store
        .grant(
            &f.workspace,
            &f.key,
            &json!({"role": "reader", "label": "limited"}),
        )
        .unwrap();
    f.store
        .graph_access(
            &f.workspace,
            &f.key,
            &json!({"repository_id": hidden, "credential_id": reader["id"], "state": "revoked"}),
        )
        .unwrap();
    f.project_all();
    let db = f.store.connect().unwrap();
    let hash = graphicle_memory::text::sha256(s(&reader, "capability").as_bytes());
    db.execute(
        "UPDATE am_jobs SET principal_hash=? WHERE kind='link'",
        [&hash],
    )
    .unwrap();
    let ran = f.link_all();
    assert_eq!(ran.len(), 1, "{ran:?}");
    assert_eq!(ran[0]["hidden_repositories"], 1, "{}", ran[0]);
    assert!(link_rows(&db, true).is_empty());
    let state = state_of(&f, &f.key);
    assert!(!state.finished && !state.started, "{state:?}");
    f.link();
    let state = state_of(&f, &f.key);
    assert!(state.finished && state.started, "{state:?}");
}

/// A waiting `link` job serves every later request. One that a restricted key
/// left waiting runs as the key that can link the whole workspace once that
/// key asks too.
#[test]
fn a_waiting_link_job_runs_as_whoever_reads_the_whole_workspace() {
    let f = Fixture::new();
    let [lib, one, hidden] = ["lib", "one", "hidden"].map(|name| f.register(name));
    let user = "from lib.core import load\n\ndef run():\n    return load()\n";
    f.commit(&lib, &python("lib", "def load():\n    return 1\n", &[]));
    f.commit(&one, &python("one", user, &["lib"]));
    f.commit(
        &hidden,
        &python("hidden", "def walk():\n    return 1\n", &[]),
    );
    let reader = f
        .store
        .grant(
            &f.workspace,
            &f.key,
            &json!({"role": "reader", "label": "limited"}),
        )
        .unwrap();
    f.store
        .graph_access(
            &f.workspace,
            &f.key,
            &json!({"repository_id": hidden, "credential_id": reader["id"], "state": "revoked"}),
        )
        .unwrap();
    f.project_all();
    let db = f.store.connect().unwrap();
    let hash = |key: &str| graphicle_memory::text::sha256(key.as_bytes());
    let waiting = || -> Vec<String> {
        rows(
            &db,
            "SELECT principal_hash FROM am_jobs WHERE kind='link' AND state IN ('queued','retry')",
            [],
        )
        .unwrap()
        .iter()
        .map(|row| s(row, "principal_hash").to_string())
        .collect()
    };
    // As if the restricted key had asked first; a key that is gone after it.
    for left in [
        hash(s(&reader, "capability")),
        hash("a key that was revoked"),
    ] {
        db.execute(
            "UPDATE am_jobs SET principal_hash=? WHERE kind='link'",
            [&left],
        )
        .unwrap();
        f.commit(&one, &python("one", &format!("{user}# {left}\n"), &["lib"]));
        f.project_all();
        assert_eq!(waiting(), [hash(&f.key)]);
    }
    f.link_all();
    assert_eq!(link_rows(&db, true).len(), 1);
    assert!(state_of(&f, &f.key).finished);
}

/// A `link` job answers everybody's request for the workspace's links: it goes
/// on under the owner's key when the key that queued it is revoked.
#[test]
fn a_link_job_outlives_the_key_that_queued_it() {
    let f = Fixture::new();
    let [lib, one] = ["lib", "one"].map(|name| f.register(name));
    f.commit(&lib, &python("lib", "def load():\n    return 1\n", &[]));
    let user = "from lib.core import load\n\ndef run():\n    return load()\n";
    f.commit(&one, &python("one", user, &["lib"]));
    f.project_all();
    let member = f
        .store
        .grant(
            &f.workspace,
            &f.key,
            &json!({"role": "collector", "label": "member"}),
        )
        .unwrap();
    let db = f.store.connect().unwrap();
    let hash = |key: &str| graphicle_memory::text::sha256(key.as_bytes());
    db.execute(
        "UPDATE am_jobs SET principal_hash=? WHERE kind='link'",
        [hash(s(&member, "capability"))],
    )
    .unwrap();
    f.store
        .revoke(&f.workspace, &f.key, s(&member, "id"))
        .unwrap();
    assert_eq!(f.link_all().len(), 1);
    assert_eq!(link_rows(&db, true).len(), 1);
}

/// `graph.stats` counts the links a key may read, and tells the size of the
/// whole database to the owner only.
#[test]
fn a_project_is_counted_as_far_as_the_key_reads() {
    let f = Fixture::new();
    let [lib, one] = ["lib", "one"].map(|name| f.register(name));
    f.commit(&lib, &python("lib", "def load():\n    return 1\n", &[]));
    let user = "from lib.core import load\n\ndef run():\n    return load()\n";
    f.commit(&one, &python("one", user, &["lib"]));
    f.project_all();
    f.link_all();
    let member = f
        .store
        .grant(
            &f.workspace,
            &f.key,
            &json!({"role": "reader", "label": "member"}),
        )
        .unwrap();
    let counts = |key: &str, project: &str| {
        let stats = f.store.graph_stats(&f.workspace, key, project).unwrap();
        (
            stats["tables"]["cross_edges"]["rows"].as_i64().unwrap(),
            stats["tables"]["cross_edges"]["content_bytes"]
                .as_i64()
                .unwrap()
                > 0,
            stats["database_bytes_all_repositories"].is_null(),
        )
    };
    assert_eq!(counts(&f.key, &lib), (1, true, false));
    assert_eq!(counts(s(&member, "capability"), &lib), (1, true, true));
    let access = |project: &str, state: &str| {
        f.store
            .graph_access(
                &f.workspace,
                &f.key,
                &json!({"repository_id": project, "credential_id": member["id"], "state": state}),
            )
            .unwrap();
    };
    access(&one, "revoked");
    assert_eq!(counts(s(&member, "capability"), &lib), (0, false, true));
    access(&one, "granted");
    assert_eq!(counts(s(&member, "capability"), &lib), (1, true, true));
}

#[test]
fn a_workspace_with_nothing_to_link_or_never_linked_is_not_behind() {
    let f = Fixture::new();
    assert!(state_of(&f, &f.key).finished);
    let lib = f.register("lib");
    f.commit(&lib, &python("lib", "def load():\n    return 1\n", &[]));
    // One project, before its graph, with it, and after its `link` job.
    for step in 0..3 {
        let state = state_of(&f, &f.key);
        assert!(state.finished && !state.started, "step {step}: {state:?}");
        if step == 0 {
            f.project_all();
        } else {
            f.link_all();
        }
    }
    // Two projects that were never linked: not finished, and not begun.
    let one = f.register("one");
    f.commit(&one, &python("one", USER, &["lib"]));
    let state = state_of(&f, &f.key);
    assert!(!state.finished && !state.started, "{state:?}");
    f.project_all();
    assert!(!state_of(&f, &f.key).started);
    f.link_all();
    let state = state_of(&f, &f.key);
    assert!(state.finished && state.started, "{state:?}");
}

/// Projects that export nothing are linked without a stored state.
#[test]
fn a_workspace_that_exports_nothing_finishes_too() {
    let f = Fixture::new();
    for name in ["notes", "plans"] {
        let id = f.register(name);
        f.commit(
            &id,
            &Files::from([("a.md".to_string(), format!("# {name}\n"))]),
        );
    }
    f.project_all();
    assert!(!state_of(&f, &f.key).finished);
    f.link_all();
    let state = state_of(&f, &f.key);
    assert!(state.finished && !state.started, "{state:?}");
}

// ---------------------------------------------------------------------------
// Leaving the graph jobs to another process

#[tokio::test]
async fn a_server_that_leaves_graph_jobs_runs_the_others() {
    let f = Fixture::new();
    let project = f.register("lib");
    f.commit(&project, &python("lib", "def load():\n    return 1\n", &[]));
    let worker = jobs::Worker::new(f.store.clone(), model::Config::default()).unwrap();
    let state = || -> String {
        f.store
            .connect()
            .unwrap()
            .query_row(
                "SELECT state FROM am_jobs WHERE kind='project'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    let left = ServeJobs::NoGraph.left();
    assert!(!worker.once_except(left).await.unwrap());
    assert_eq!(state(), "queued");

    // Nothing takes it: the server can say so, with the command that would.
    let waiting = |mode| f.store.read(|db| serve_jobs::waiting(db, mode)).unwrap();
    assert_eq!(waiting(ServeJobs::All), None);
    let found = waiting(ServeJobs::NoGraph).expect("a waiting job");
    assert_eq!(
        (found.jobs, found.kinds.as_slice()),
        (1, &["project".to_string()][..])
    );
    assert!(!found.for_at_least(Duration::from_secs(3600)));
    assert!(found.for_at_least(Duration::ZERO));
    let notice = found.notice(ServeJobs::NoGraph, f.dir.path());
    assert!(
        notice.contains("no process runs it") && notice.contains("worker"),
        "{notice}"
    );

    // Another process on such a job takes the others in turn.
    let job = f.store.lease_job().unwrap().expect("the project job");
    assert_eq!(waiting(ServeJobs::NoGraph), None);
    let result = jobs::run_projection(&f.store, &job);
    f.store.finish_job(&job, result).unwrap();
    assert_eq!(state(), "complete");
    // A worker without the setting runs what is left.
    assert!(worker.once().await.unwrap());
    assert_eq!(waiting(ServeJobs::None), None);
}

// ---------------------------------------------------------------------------
// Waiting

#[test]
fn a_writer_waits_for_the_store_and_says_who_holds_it() {
    let f = Fixture::new();
    let attempt = || -> graphicle_runtime::Result<()> {
        let mut db = f.store.connect()?;
        db.busy_timeout(Duration::from_millis(50))?;
        db.transaction_with_behavior(TransactionBehavior::Immediate)?
            .commit()?;
        Ok(())
    };
    let mut holding = f.store.connect().unwrap();
    let held = holding
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    // Past the limit it fails, and names the holder and what to do.
    let refused = sync_wait::patiently(&f.store, Duration::ZERO, false, attempt).unwrap_err();
    assert!(
        refused
            .message
            .starts_with("The store is still being written by "),
        "{}",
        refused.message
    );
    assert!(
        refused.message.contains("Run the command again"),
        "{}",
        refused.message
    );
    if f.store.engine() == graphicle_runtime::db::Engine::Postgres {
        assert!(
            refused.message.contains("database session"),
            "{}",
            refused.message
        );
    }
    // Within it, the write goes through once the lock is free.
    let tries = Cell::new(0);
    let mut held = Some(held);
    sync_wait::patiently(&f.store, Duration::from_secs(60), false, || {
        tries.set(tries.get() + 1);
        if tries.get() == 3 {
            held.take().unwrap().commit().unwrap();
        }
        attempt()
    })
    .unwrap();
    assert_eq!(tries.get(), 3);
    // Any other failure is not waited for.
    let mut calls = 0;
    let other = sync_wait::patiently(&f.store, Duration::from_secs(60), false, || {
        calls += 1;
        Err::<(), _>(graphicle_runtime::Error::bad("not a lock"))
    });
    assert_eq!(
        (other.unwrap_err().message.as_str(), calls),
        ("not a lock", 1)
    );
}

/// The program on `data`, with a home of its own. It uses the test run's
/// database, if one is set.
fn program(home: &Path, data: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
    crate::child_env::home(&mut command, home)
        .arg("--data-dir")
        .arg(data)
        .args(args)
        .current_dir(home);
    output(&mut command)
}

fn output(command: &mut Command) -> Output {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::fork_guard::spawn(command)
        .unwrap()
        .wait_with_output()
        .unwrap()
}

fn reply(output: &Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn sync_wait_returns_with_the_links_done() {
    let root = TempDir::new().unwrap();
    let (home, data) = (root.path().join("home"), root.path().join("data"));
    let folder = |name: &str, files: &Files| {
        let folder = home.join(name);
        for (path, text) in files {
            let path = folder.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        folder.to_string_lossy().into_owned()
    };
    let lib = folder("lib", &python("lib", "def load():\n    return 1\n", &[]));
    let user = folder(
        "user",
        &python(
            "user",
            "from lib.core import load\n\ndef run():\n    return load()\n",
            &["lib"],
        ),
    );
    reply(&program(&home, &data, &["sync", &lib, "--json"]));
    // The graph is left for later: `--wait` cannot go with that.
    let refused = program(&home, &data, &["sync", &user, "--no-graph", "--wait"]);
    assert!(!refused.status.success());
    let synced = reply(&program(&home, &data, &["sync", &user, "--wait", "--json"]));
    assert!(
        matches!(s(&synced["graph"], "status"), "built" | "current"),
        "{synced}"
    );
    assert_eq!(synced["links"]["status"], "linked", "{synced}");
    let store = Store::open(&data).unwrap();
    let db = store.connect().unwrap();
    let count = |sql: &str| -> i64 { db.query_row(sql, [], |row| row.get(0)).unwrap() };
    assert_eq!(
        count(
            "SELECT count(*) FROM am_jobs WHERE kind IN ('project','link') AND state<>'complete'"
        ),
        0
    );
    assert!(count("SELECT count(*) FROM gf_cross_edges WHERE valid_to_episode IS NULL") > 0);

    // A link job another process queued is run here, and so is one whose
    // process died, though the folder did not change.
    for left in [
        "state='queued',not_before='2000-01-01T00:00:00.000000Z'",
        "state='running',lease_token='gone',lease_until='2000-01-01T00:00:00.000000Z',not_before='2000-01-01T00:00:00.000000Z'",
        "state='running',attempt=max_attempts,lease_token='gone',lease_until='2000-01-01T00:00:00.000000Z'",
    ] {
        db.execute(&format!("UPDATE am_jobs SET {left} WHERE kind='link'"), [])
            .unwrap();
        let again = reply(&program(&home, &data, &["sync", &user, "--wait", "--json"]));
        assert_eq!(again["links"]["status"], "linked", "{left}: {again}");
        assert_eq!(
            count(
                "SELECT count(*) FROM am_jobs WHERE kind='link' AND state IN ('queued','retry','running')"
            ),
            0,
            "{left}"
        );
    }
}

#[test]
fn a_mistyped_serve_setting_is_refused() {
    let root = TempDir::new().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
    crate::child_env::home(&mut command, &home)
        .arg("--data-dir")
        .arg(root.path().join("data"))
        .args(["serve", "--port", "0"])
        .env(serve_jobs::ENV, "sometimes");
    let refused = output(&mut command);
    assert!(!refused.status.success());
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(
        error.contains(serve_jobs::ENV) && error.contains("no-graph"),
        "{error}"
    );
}
