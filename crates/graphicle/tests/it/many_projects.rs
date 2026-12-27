//! One server with many projects, as its operator sees it: through the
//! program and the store only. The server can leave the graph jobs to another
//! process, a sync waits while the store is written, and what a stopped link
//! finished is kept. A store that sets nothing works as it always did, and a
//! store an earlier release wrote links like a new one.
use graphicle_runtime::{
    db::{Connection, Engine, TransactionBehavior},
    jobs,
    store::Store,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const PAST: &str = "2000-01-01T00:00:00.000000Z";

/// Project folders under a home of their own, and the data folder.
struct Desk {
    _dir: TempDir,
    home: PathBuf,
    data: PathBuf,
}

impl Desk {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        Self {
            data: dir.path().join("data"),
            home,
            _dir: dir,
        }
    }
    /// Write a Python project `name` whose `core` module is `body`.
    fn project(&self, name: &str, body: &str, needs: &[&str]) -> String {
        let folder = self.home.join(name);
        std::fs::create_dir_all(folder.join(name)).unwrap();
        let needs: Vec<String> = needs.iter().map(|need| format!("\"{need}\"")).collect();
        std::fs::write(
            folder.join("pyproject.toml"),
            format!(
                "[project]\nname = \"{name}\"\nversion = \"1.0.0\"\ndependencies = [{}]\n",
                needs.join(", ")
            ),
        )
        .unwrap();
        std::fs::write(folder.join(name).join("__init__.py"), "").unwrap();
        std::fs::write(folder.join(name).join("core.py"), body).unwrap();
        folder.to_string_lossy().into_owned()
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
        crate::child_env::home(&mut command, &self.home)
            .arg("--data-dir")
            .arg(&self.data)
            .args(args)
            .current_dir(&self.home)
            .env_remove("GRAPHICLE_SERVE_JOBS")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }
    fn run(&self, args: &[&str]) -> Output {
        crate::fork_guard::spawn(&mut self.command(args))
            .unwrap()
            .wait_with_output()
            .unwrap()
    }
    fn ok(&self, args: &[&str]) -> Value {
        let output = self.run(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }
    fn store(&self) -> Store {
        Store::open(&self.data).unwrap()
    }
    /// `lib`, `one` and `two`, which import from it, and `apart`, which does
    /// not, synced in that order with their graphs left to be built.
    fn workspace(&self) {
        let user = "from lib.core import load\nimport missing\n\ndef run():\n    return load()\n";
        for folder in [
            self.project("lib", "def load():\n    return 1\n", &[]),
            self.project("one", user, &["lib", "missing"]),
            self.project("two", user, &["lib", "missing"]),
            self.project("apart", "def walk():\n    return 1\n", &[]),
        ] {
            self.ok(&["sync", &folder, "--no-graph", "--json"]);
        }
    }
    /// Run the waiting jobs one by one in processes of their own.
    fn work(&self) {
        while self.ok(&["worker", "--once"])["processed"] == true {}
    }
    /// A running `graphicle serve` and what it has said on standard error.
    fn serve(&self, setting: Option<&str>) -> Server {
        let mut command = self.command(&["serve", "--port", "0"]);
        if let Some(setting) = setting {
            command.env("GRAPHICLE_SERVE_JOBS", setting);
        }
        let mut child = crate::fork_guard::spawn(command.stdout(Stdio::null())).unwrap();
        let said = Arc::new(Mutex::new(String::new()));
        let lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let heard = said.clone();
        std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                let mut heard = heard.lock().unwrap();
                heard.push_str(&line);
                heard.push('\n');
            }
        });
        let server = Server { child, said };
        let began = Instant::now();
        while !server.said().contains("Graphicle is ready at") {
            assert!(
                began.elapsed() < Duration::from_secs(60),
                "the server did not start: {}",
                server.said()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        server
    }
}

struct Server {
    child: Child,
    said: Arc<Mutex<String>>,
}

impl Server {
    fn said(&self) -> String {
        self.said.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `kind state` of every graph job, sorted.
fn graph_jobs(db: &Connection) -> Vec<String> {
    let mut found: Vec<String> = db
        .prepare("SELECT kind,state FROM am_jobs WHERE kind IN ('project','link')")
        .unwrap()
        .query_map([], |row| {
            Ok(format!(
                "{} {}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    found.sort();
    found
}

fn names(db: &Connection) -> BTreeMap<String, String> {
    db.prepare("SELECT id,name FROM repo_projects")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// The live links and unresolved imports with projects by name and without
/// row ids, times and stable ids, which hold the projects' random ids: two
/// stores of the same folders have the same ones.
fn links(db: &Connection) -> Vec<String> {
    let names = names(db);
    let mut found = Vec::new();
    for (table, columns) in [
        (
            "gf_cross_edges",
            "source_repository_id,source_episode,source_node_id,target_repository_id,target_episode,target_node_id,relation,confidence,derivation,module_path,symbol,line,version_constraint,exporter_version,version_status",
        ),
        (
            "gf_cross_unresolved",
            "source_repository_id,source_episode,source_node_id,relpath,line,module_path,symbol,package,reason,candidates,exporter_episodes,version_constraint,exporter_version",
        ),
    ] {
        let width = columns.split(',').count();
        let mut statement = db
            .prepare(&format!(
                "SELECT {columns} FROM {table} WHERE valid_to_episode IS NULL"
            ))
            .unwrap();
        let mut rows = statement.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            let mut text = table.to_string();
            for at in 0..width {
                let value: graphicle_runtime::db::types::Value = row.get(at).unwrap();
                text.push_str(&format!("|{value:?}"));
            }
            for (id, name) in &names {
                text = text.replace(id, name);
            }
            found.push(text);
        }
    }
    found.sort();
    found
}

/// The projects with a live link into another, by name.
fn linked(db: &Connection) -> BTreeSet<String> {
    let names = names(db);
    db.prepare(
        "SELECT DISTINCT source_repository_id FROM gf_cross_edges WHERE valid_to_episode IS NULL",
    )
    .unwrap()
    .query_map([], |row| row.get::<_, String>(0))
    .unwrap()
    .map(|id| names[&id.unwrap()].clone())
    .collect()
}

// ---------------------------------------------------------------------------
// The server and the graph jobs

#[test]
fn a_server_told_to_leaves_graph_jobs_to_another_process() {
    let desk = Desk::new();
    desk.workspace();
    let store = desk.store();
    let db = store.connect().unwrap();
    let waiting = vec!["project queued"; 4];
    assert_eq!(graph_jobs(&db), waiting);

    let server = desk.serve(Some("no-graph"));
    // Longer than a server that takes them needs to start on the first.
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(6) {
        assert_eq!(
            graph_jobs(&db),
            waiting,
            "the server took a graph job it was told to leave"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        server.said().contains("graphicle worker"),
        "it says what runs them: {}",
        server.said()
    );
    // Another process does the work beside it.
    desk.work();
    assert!(
        graph_jobs(&db).iter().all(|job| job.ends_with("complete")),
        "{:?}",
        graph_jobs(&db)
    );
    assert_eq!(linked(&db), BTreeSet::from(["one".into(), "two".into()]));
}

/// The setup of one person on one machine sets nothing, and nothing changes
/// for it: the server runs every job itself and says nothing about jobs, and
/// a sync builds the graph, links, and replies as before.
#[test]
fn without_settings_the_server_and_a_sync_do_all_the_work() {
    let desk = Desk::new();
    desk.workspace();
    let store = desk.store();
    let db = store.connect().unwrap();
    let server = desk.serve(None);
    let began = Instant::now();
    loop {
        let jobs = graph_jobs(&db);
        if jobs.iter().any(|job| job == "link complete")
            && jobs.iter().all(|job| job.ends_with("complete"))
        {
            break;
        }
        assert!(
            began.elapsed() < Duration::from_secs(120),
            "the server left jobs: {jobs:?}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(linked(&db), BTreeSet::from(["one".into(), "two".into()]));
    let said = server.said();
    assert!(
        !said.contains("--jobs") && !said.contains("worker"),
        "{said}"
    );
    drop(server);

    // A sync alone, with no server: the graph and the links, in one command.
    let folder = desk.project(
        "two",
        "from lib.core import load\n\ndef run():\n    return load()\n",
        &["lib"],
    );
    let synced = desk.ok(&["sync", &folder, "--json"]);
    assert_eq!(synced["graph"]["status"], "built", "{synced}");
    assert!(synced.get("links").is_none(), "{synced}");
    assert!(
        graph_jobs(&db).iter().all(|job| job.ends_with("complete")),
        "{:?}",
        graph_jobs(&db)
    );
}

// ---------------------------------------------------------------------------
// A second writer

/// Another process holds the store's write lock for longer than one attempt
/// waits, as a large projection does: until the sync says that it waits. An
/// attempt is 10 seconds of SQLite's own count, which a busy machine stretches.
#[test]
fn a_sync_waits_while_another_process_writes_the_store() {
    let desk = Desk::new();
    desk.workspace();
    let store = desk.store();
    let folder = desk.project("apart", "def walk():\n    return 2\n", &[]);
    let mut holder = store.connect().unwrap();
    let held = holder
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let mut sync =
        crate::fork_guard::spawn(&mut desk.command(&["sync", &folder, "--no-graph", "--json"]))
            .unwrap();
    let lines = BufReader::new(sync.stderr.take().unwrap()).lines();
    let (heard, said) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in lines.map_while(Result::ok) {
            heard.send(line).unwrap();
        }
    });
    let began = Instant::now();
    let mut error = String::new();
    while !error.contains("the store is being written by") {
        let left = Duration::from_secs(60).saturating_sub(began.elapsed());
        let Ok(line) = said.recv_timeout(left) else {
            break;
        };
        error.push_str(&line);
        error.push('\n');
    }
    held.commit().unwrap();
    let output = sync.wait_with_output().unwrap();
    reader.join().unwrap();
    error.extend(said.try_iter().map(|line| line + "\n"));
    assert!(output.status.success(), "the sync failed: {error}");
    assert!(
        error.contains("the store is being written by"),
        "it says what it waits for: {error}"
    );
    let synced: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(synced["replayed"], false, "{synced}");
}

/// Commits follow each other while the store is busy, and each starts the
/// quiet sync of a Git hook. They must not pile up, and the last commit must
/// be in the store in the end.
#[test]
fn quiet_syncs_of_many_commits_do_not_pile_up_and_sync_the_last() {
    let desk = Desk::new();
    desk.workspace();
    let store = desk.store();
    let body = |n: usize| format!("def walk():\n    return {n}\n");
    let mut holder = store.connect().unwrap();
    let held = holder
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let mut syncs = Vec::new();
    for n in 1..=10 {
        let folder = desk.project("apart", &body(n), &[]);
        syncs.push(
            crate::fork_guard::spawn(&mut desk.command(&[
                "sync",
                &folder,
                "--quiet",
                "--no-graph",
            ]))
            .unwrap(),
        );
        std::thread::sleep(Duration::from_millis(300));
    }
    std::thread::sleep(Duration::from_secs(2));
    let mut waiting = 0;
    for sync in &mut syncs {
        waiting += usize::from(sync.try_wait().unwrap().is_none());
    }
    // Longer than one attempt waits for the lock.
    std::thread::sleep(Duration::from_secs(9));
    held.commit().unwrap();
    for sync in syncs {
        let output = sync.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    assert_eq!(waiting, 2, "one sync runs and one waits");
    let last: i64 = store
        .connect()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM repo_heads WHERE path='apart/core.py' AND sha256=?",
            [graphicle_memory::text::sha256(body(10).as_bytes())],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(last, 1, "the last commit is in the store");
}

/// Ctrl-C ends each wait of a sync at once: for the store (to open a SQLite
/// one, to write a PostgreSQL one, which opens without the lock) and, with
/// `--wait`, for the links.
#[cfg(unix)]
#[test]
fn an_interrupt_ends_a_waiting_sync_at_once() {
    use std::os::unix::process::ExitStatusExt;
    let desk = Desk::new();
    desk.workspace();
    desk.work();
    let store = desk.store();
    let interrupted = |args: &[&str], until: &str| {
        let mut sync = crate::fork_guard::spawn(&mut desk.command(args)).unwrap();
        let mut lines = BufReader::new(sync.stderr.take().unwrap()).lines();
        let mut heard = Vec::new();
        while !heard.iter().any(|line: &String| line.contains(until)) {
            match lines.next() {
                Some(line) => heard.push(line.unwrap()),
                None => panic!("the sync ended without waiting: {heard:?}"),
            }
        }
        let asked = Instant::now();
        let sent = Command::new("kill")
            .args(["-INT", &sync.id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
        let ended = sync.wait().unwrap();
        assert!(
            asked.elapsed() < Duration::from_secs(2),
            "{:?}",
            asked.elapsed()
        );
        assert_eq!(ended.signal(), Some(2), "{ended:?}");
        heard.extend(lines.map_while(Result::ok));
        heard
    };
    let folder = desk.project("apart", "def walk():\n    return 3\n", &[]);
    let mut holder = store.connect().unwrap();
    let held = holder
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    // It has said so after one attempt, and is in another now.
    let heard = interrupted(
        &["sync", &folder, "--no-graph", "--json"],
        "the store is being written by",
    );
    assert_eq!(heard.len(), 1, "one message: {heard:?}");
    held.commit().unwrap();

    // Another process holds the link job.
    let db = store.connect().unwrap();
    db.execute(
        "UPDATE am_jobs SET state='running',lease_token='elsewhere',lease_until='2999-01-01T00:00:00.000000Z' WHERE kind='link'",
        [],
    )
    .unwrap();
    let folder = desk.project("one", "def run():\n    return 3\n", &[]);
    interrupted(
        &["sync", &folder, "--wait", "--json"],
        "to link the imports",
    );
}

/// A link job lost with its process is asked for again, also when another
/// process finds that out first: it says nothing about the links.
#[test]
fn a_waiting_sync_asks_again_for_a_link_job_lost_elsewhere() {
    let desk = Desk::new();
    desk.workspace();
    desk.work();
    let store = desk.store();
    let db = store.connect().unwrap();
    db.execute(
        "UPDATE am_jobs SET state='running',lease_token='elsewhere',lease_until='2999-01-01T00:00:00.000000Z' WHERE kind='link'",
        [],
    )
    .unwrap();
    let folder = desk.project("one", "def run():\n    return 3\n", &[]);
    let mut sync =
        crate::fork_guard::spawn(&mut desk.command(&["sync", &folder, "--wait", "--json"]))
            .unwrap();
    let mut lines = BufReader::new(sync.stderr.take().unwrap()).lines();
    loop {
        let line = lines.next().expect("the sync ended without waiting");
        if line.unwrap().contains("to link the imports") {
            break;
        }
    }
    let lost = db
        .execute(
            "UPDATE am_jobs SET state='failed',error='Worker lease expired; inference billing may be unknown',lease_token=NULL,lease_until=NULL WHERE kind='link' AND state='running'",
            [],
        )
        .unwrap();
    assert!(lost > 0);
    let said: Vec<String> = lines.map_while(Result::ok).collect();
    let output = sync.wait_with_output().unwrap();
    assert!(output.status.success(), "{said:?} {output:?}");
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["links"]["status"], "linked", "{reply:#}");
}

/// `graphicle status` prints one line while links are unfinished, and only
/// then; its JSON never changes for it.
#[test]
fn status_says_when_the_links_are_not_finished() {
    let desk = Desk::new();
    let line = |project: &str| -> Option<String> {
        let output = crate::fork_guard::spawn(
            desk.command(&["status", "--project", project])
                .env("GRAPHICLE_OUTPUT", "text"),
        )
        .unwrap()
        .wait_with_output()
        .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .find(|line| line.starts_with("Links"))
            .map(str::to_string)
    };
    // One project, then four that were never linked.
    let lib = desk.project("lib", "def load():\n    return 1\n", &[]);
    desk.ok(&["sync", &lib, "--json"]);
    assert_eq!(line(&lib), None);
    desk.workspace();
    assert_eq!(line(&lib), None);
    desk.work();
    assert_eq!(line(&lib), None);
    let keys =
        |value: &Value| -> Vec<String> { value.as_object().unwrap().keys().cloned().collect() };
    let finished = keys(&desk.ok(&["status", "--project", &lib, "--json"]));

    let two = desk.project("two", "def run():\n    return 3\n", &[]);
    desk.ok(&["sync", &two, "--no-graph", "--json"]);
    let said = line(&lib).expect("the line");
    assert!(said.contains("not finished for two:"), "{said}");
    assert!(said.contains("sync --wait"), "{said}");
    assert_eq!(
        keys(&desk.ok(&["status", "--project", &lib, "--json"])),
        finished
    );
    desk.work();
    assert_eq!(line(&lib), None);
}

// ---------------------------------------------------------------------------
// Linking

/// Make every write of a link from `project` fail, as a process killed there
/// would leave it.
fn refuse_links_of(db: &Connection, project: &str) {
    let sql = if db.engine() == Engine::Postgres {
        format!(
            "CREATE FUNCTION stop_links() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'stopped here'; END $$; \
             CREATE TRIGGER stop_links BEFORE INSERT ON gf_cross_edges FOR EACH ROW WHEN (NEW.source_repository_id='{project}') EXECUTE FUNCTION stop_links();"
        )
    } else {
        format!(
            "CREATE TRIGGER stop_links BEFORE INSERT ON gf_cross_edges WHEN NEW.source_repository_id='{project}' BEGIN SELECT RAISE(ABORT,'stopped here'); END;"
        )
    };
    db.execute_batch(&sql).unwrap();
}

fn allow_links(db: &Connection) {
    db.execute_batch(if db.engine() == Engine::Postgres {
        "DROP TRIGGER stop_links ON gf_cross_edges;"
    } else {
        "DROP TRIGGER stop_links;"
    })
    .unwrap();
}

/// Lease and run the waiting `link` job here: its result, or its error.
fn link(store: &Store) -> Result<Value, String> {
    let job = store
        .lease_job_excluding(&["project"])
        .unwrap()
        .expect("a link job");
    let result = jobs::run_link(store, &job);
    let told = match &result {
        Ok(value) => Ok(value.clone()),
        Err(error) => Err(error.message.clone()),
    };
    store.finish_job(&job, result).unwrap();
    told
}

fn project_jobs(store: &Store) {
    while let Some(job) = store.lease_job_excluding(&["link"]).unwrap() {
        let result = jobs::run_projection(store, &job);
        assert!(result.is_ok(), "{result:?}");
        store.finish_job(&job, result).unwrap();
    }
}

#[test]
fn a_link_that_stops_keeps_the_projects_it_finished() {
    let desk = Desk::new();
    desk.workspace();
    let store = desk.store();
    let db = store.connect().unwrap();
    project_jobs(&store);
    let ids: BTreeMap<String, String> = names(&db)
        .into_iter()
        .map(|(id, name)| (name, id))
        .collect();
    refuse_links_of(&db, &ids["two"]);
    let error = link(&store).unwrap_err();
    assert!(error.contains("stopped here"), "{error}");
    assert_eq!(
        linked(&db),
        BTreeSet::from(["one".into()]),
        "what the link finished before it stopped"
    );
    // The next attempt does what is left: the project it stopped at, and the
    // one after it, which it never reached.
    allow_links(&db);
    db.execute(
        "UPDATE am_jobs SET not_before=? WHERE kind='link' AND state='retry'",
        [PAST],
    )
    .unwrap();
    let result = link(&store).unwrap();
    assert_eq!(
        (&result["relinked"], &result["reused"]),
        (
            &serde_json::json!([ids["two"], ids["apart"]]),
            &serde_json::json!([ids["lib"], ids["one"]])
        ),
        "{result}"
    );
    assert_eq!(linked(&db), BTreeSet::from(["one".into(), "two".into()]));
}

#[test]
fn a_changed_export_links_its_importers_again_and_no_other_project() {
    let desk = Desk::new();
    desk.workspace();
    let store = desk.store();
    let db = store.connect().unwrap();
    project_jobs(&store);
    link(&store).unwrap();
    let folder = desk.project(
        "lib",
        "def load():\n    return 1\n\ndef save():\n    return 2\n",
        &[],
    );
    desk.ok(&["sync", &folder, "--no-graph", "--json"]);
    project_jobs(&store);
    let result = link(&store).unwrap();
    let names = names(&db);
    let relinked: BTreeSet<&str> = result["relinked"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| names[id.as_str().unwrap()].as_str())
        .collect();
    assert_eq!(relinked, BTreeSet::from(["lib", "one", "two"]), "{result}");
}

/// A sync back to files that were synced before builds no graph, since that
/// one is recorded. The links must follow the files all the same, not stay
/// those of the files in between.
#[test]
fn a_sync_back_to_earlier_files_links_them_again() {
    let desk = Desk::new();
    desk.workspace();
    desk.work();
    let store = desk.store();
    let db = store.connect().unwrap();
    let first = links(&db);
    assert!(first.iter().any(|row| row.contains("lib_core_load")));

    let between = desk.project("lib", "def save():\n    return 1\n", &[]);
    desk.ok(&["sync", &between, "--no-graph", "--json"]);
    desk.work();
    assert_ne!(
        links(&db),
        first,
        "`load` is gone from the files in between"
    );

    let back = desk.project("lib", "def load():\n    return 1\n", &[]);
    desk.ok(&["sync", &back, "--no-graph", "--json"]);
    desk.work();
    assert_eq!(links(&db), first);
}

// ---------------------------------------------------------------------------
// Two processes and one workspace's links

/// `signal` (`-STOP`, `-CONT`, `-KILL`) sent to a process.
#[cfg(unix)]
fn signal(process: &Child, signal: &str) {
    let sent = Command::new("kill")
        .args([signal, &process.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success(), "kill {signal}");
}

#[cfg(unix)]
fn links_running(db: &Connection) -> i64 {
    db.query_row(
        "SELECT count(*) FROM am_jobs WHERE kind='link' AND state='running'",
        [],
        |row| row.get(0),
    )
    .unwrap()
}

/// Hold `process` still in the middle of its `link` job, at a moment when it
/// does not have the store's write lock.
#[cfg(unix)]
fn stop_in_its_link(store: &Store, process: &Child) {
    let db = store.connect().unwrap();
    let began = Instant::now();
    while links_running(&db) == 0 {
        assert!(
            began.elapsed() < Duration::from_secs(120),
            "it never linked: {:?}",
            graph_jobs(&db)
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    loop {
        signal(process, "-STOP");
        assert_eq!(
            links_running(&db),
            1,
            "the link was over before it could be stopped"
        );
        let mut writer = store.connect().unwrap();
        writer.busy_timeout(Duration::from_millis(200)).unwrap();
        let free = writer
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .is_ok();
        if free {
            return;
        }
        signal(process, "-CONT");
        std::thread::sleep(Duration::from_millis(3));
    }
}

/// The workspace of [`Desk::workspace`] and more projects, enough that a link
/// of them takes a while. Their graphs are built, and one `link` job waits.
#[cfg(unix)]
fn ready_to_link() -> (Desk, Store) {
    let desk = Desk::new();
    desk.workspace();
    let mut body = String::from("from lib.core import load\n\n");
    for at in 0..200 {
        body.push_str(&format!("def step{at}():\n    return load()\n\n"));
    }
    for at in 0..12 {
        let folder = desk.project(&format!("more{at}"), &body, &["lib"]);
        desk.ok(&["sync", &folder, "--no-graph", "--json"]);
    }
    let store = desk.store();
    project_jobs(&store);
    assert_eq!(
        graph_jobs(&store.connect().unwrap())
            .iter()
            .filter(|job| job.starts_with("link"))
            .collect::<Vec<_>>(),
        ["link queued"]
    );
    (desk, store)
}

/// `two` without its import of `lib`: once this is linked, `two` has no link.
#[cfg(unix)]
const WITHOUT_LIB: &str = "def run():\n    return 3\n";

/// While one process links the workspace, a sync of `two` comes in. The first
/// is held still until the sync's own `link` job waits; from then on no two
/// `link` jobs may run at once, and when both processes have ended nothing
/// waits: whoever made the first links made these too.
#[cfg(unix)]
fn a_sync_comes_in_while_another_process_links(first: &dyn Fn(&Desk) -> Vec<String>) {
    let (desk, store) = ready_to_link();
    let db = store.connect().unwrap();
    let arguments = first(&desk);
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let mut linking =
        crate::fork_guard::spawn(desk.command(&arguments).stdin(Stdio::piped())).unwrap();
    stop_in_its_link(&store, &linking);

    let two = desk.project("two", WITHOUT_LIB, &[]);
    let mut sync = crate::fork_guard::spawn(&mut desk.command(&["sync", &two, "--json"])).unwrap();
    let began = Instant::now();
    loop {
        let jobs = graph_jobs(&db);
        if jobs.contains(&"link queued".to_string())
            && !jobs
                .iter()
                .any(|job| job.starts_with("project") && job != "project complete")
        {
            break;
        }
        assert!(
            began.elapsed() < Duration::from_secs(120),
            "the sync queued no link job: {jobs:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(links_running(&db), 1);
    // `graphicle mcp` ends when its input does.
    drop(linking.stdin.take());
    signal(&linking, "-CONT");

    let began = Instant::now();
    let mut most = 0;
    while linking.try_wait().unwrap().is_none() || sync.try_wait().unwrap().is_none() {
        most = most.max(links_running(&db));
        assert!(
            began.elapsed() < Duration::from_secs(120),
            "still running: {:?}",
            graph_jobs(&db)
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    let (linking, sync) = (
        linking.wait_with_output().unwrap(),
        sync.wait_with_output().unwrap(),
    );
    assert!(linking.status.success(), "{linking:?}");
    assert!(sync.status.success(), "{sync:?}");
    let reply: Value = serde_json::from_slice(&sync.stdout).unwrap();
    assert_eq!(reply["graph"]["status"], "built", "{reply}");
    assert_eq!(most, 1, "one link at a time");
    let jobs = graph_jobs(&db);
    assert!(jobs.iter().all(|job| job.ends_with("complete")), "{jobs:?}");
    let runs: (i64, i64) = db
        .query_row(
            "SELECT count(*),sum(attempt) FROM am_jobs WHERE kind='link'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(runs, (2, 2), "each link job ran once");
    let linked = linked(&db);
    assert!(
        linked.contains("one") && linked.contains("more11") && !linked.contains("two"),
        "{linked:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_sync_leaves_its_links_to_a_sync_that_links() {
    a_sync_comes_in_while_another_process_links(&|desk| {
        let apart = desk.project("apart", "def walk():\n    return 2\n", &[]);
        vec!["sync".into(), apart, "--json".into()]
    });
}

#[cfg(unix)]
#[test]
fn a_sync_leaves_its_links_to_a_sync_that_waits_for_links() {
    // Nothing changed in `lib`: this one only waits for the links, and makes
    // them itself since no other process does.
    a_sync_comes_in_while_another_process_links(&|desk| {
        let lib = desk.home.join("lib").to_string_lossy().into_owned();
        vec!["sync".into(), lib, "--wait".into(), "--json".into()]
    });
}

#[cfg(unix)]
#[test]
fn a_sync_leaves_its_links_to_a_worker_that_runs_once() {
    a_sync_comes_in_while_another_process_links(&|_| vec!["worker".into(), "--once".into()]);
}

#[cfg(unix)]
#[test]
fn a_sync_leaves_its_links_to_an_mcp_server_whose_client_leaves() {
    a_sync_comes_in_while_another_process_links(&|desk| {
        let lib = desk.home.join("lib").to_string_lossy().into_owned();
        vec!["mcp".into(), "--project".into(), lib]
    });
}

/// The process that links is killed. Its job still counts as running until
/// its lease ends, and the sync that comes next is the only process left: it
/// waits for that and makes all the links.
#[cfg(unix)]
#[test]
fn a_sync_after_a_killed_one_links_when_its_lease_has_ended() {
    let (desk, store) = ready_to_link();
    let db = store.connect().unwrap();
    let apart = desk.project("apart", "def walk():\n    return 2\n", &[]);
    let mut killed =
        crate::fork_guard::spawn(&mut desk.command(&["sync", &apart, "--json"])).unwrap();
    stop_in_its_link(&store, &killed);
    signal(&killed, "-KILL");
    killed.wait().unwrap();
    // The rest of a lease of four minutes, made short.
    let until = (chrono::Utc::now() + chrono::Duration::seconds(20))
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    db.execute(
        "UPDATE am_jobs SET lease_until=? WHERE kind='link' AND state='running'",
        [&until],
    )
    .unwrap();

    let two = desk.project("two", WITHOUT_LIB, &[]);
    desk.ok(&["sync", &two, "--json"]);
    assert!(
        graphicle_runtime::now() > until,
        "it linked beside a job that still had its lease"
    );
    let jobs = graph_jobs(&db);
    assert!(jobs.iter().all(|job| job.ends_with("complete")), "{jobs:?}");
    let linked = linked(&db);
    assert!(
        linked.contains("one") && linked.contains("more11") && !linked.contains("two"),
        "{linked:?}"
    );
}

// ---------------------------------------------------------------------------
// A store of an earlier release

/// `gf_cross_link_state` as release 0.1.28 created it.
const LINK_STATE_0_1_28: &str = "CREATE TABLE gf_cross_link_state (
    repository_id TEXT PRIMARY KEY REFERENCES repo_projects(id) ON DELETE CASCADE,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    episode TEXT NOT NULL, format TEXT NOT NULL, export_index TEXT NOT NULL,
    inputs TEXT, edges INTEGER, unresolved INTEGER, created_at TEXT NOT NULL)";

fn column_names(db: &Connection, table: &str) -> Vec<String> {
    let statement = db.prepare(&format!("SELECT * FROM {table}")).unwrap();
    statement
        .column_names()
        .iter()
        .map(|name| name.to_string())
        .collect()
}

/// `CREATE TABLE IF NOT EXISTS` leaves a table that exists as it is, so the
/// columns the new link state needs are added when a store is opened. The
/// store then links as one made by this release does.
#[test]
fn a_store_of_the_last_release_gains_the_columns_and_links_like_a_new_one() {
    let old = Desk::new();
    old.workspace();
    old.work();
    {
        let store = old.store();
        let db = store.connect().unwrap();
        let state: Vec<(String, String, String, String)> = db
            .prepare(
                "SELECT repository_id,workspace_id,episode,export_index FROM gf_cross_link_state",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(state.len(), 4);
        db.execute_batch("DROP TABLE gf_cross_link_state").unwrap();
        db.execute_batch(LINK_STATE_0_1_28).unwrap();
        for (repository, workspace, episode, index) in &state {
            db.execute(
                "INSERT INTO gf_cross_link_state(repository_id,workspace_id,episode,format,export_index,inputs,edges,unresolved,created_at) \
                 VALUES(?,?,?,'xrepo-link-1/0.1.28',?,'as-linked',0,0,?)",
                [repository, workspace, episode, index, &PAST.to_string()],
            )
            .unwrap();
        }
        if store.engine() == Engine::Postgres {
            // What a store records of the program that last opened it.
            db.execute("UPDATE store_schema SET digest='0.1.28'", [])
                .unwrap();
        }
        let columns = column_names(&db, "gf_cross_link_state");
        assert!(!columns.contains(&"surface".to_string()), "{columns:?}");
    }

    // The next command brings the store up to date, and links it again.
    let changed = "def load():\n    return 1\n\ndef save():\n    return 2\n";
    let folder = old.project("lib", changed, &[]);
    old.ok(&["sync", &folder, "--no-graph", "--json"]);
    old.work();
    let new = Desk::new();
    new.workspace();
    let folder = new.project("lib", changed, &[]);
    new.ok(&["sync", &folder, "--no-graph", "--json"]);
    new.work();

    let (old, new) = (old.store(), new.store());
    let (old, new) = (old.connect().unwrap(), new.connect().unwrap());
    let columns = |db: &Connection| -> BTreeSet<String> {
        column_names(db, "gf_cross_link_state")
            .into_iter()
            .collect()
    };
    assert!(columns(&old).contains("surface") && columns(&old).contains("mentions"));
    assert_eq!(columns(&old), columns(&new));
    let expected = links(&new);
    assert!(!expected.is_empty());
    assert_eq!(links(&old), expected);
    let state = |db: &Connection| -> i64 {
        db.query_row(
            "SELECT count(*) FROM gf_cross_link_state WHERE surface IS NOT NULL AND mentions IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .unwrap()
    };
    assert_eq!((state(&old), state(&new)), (4, 4));
}
