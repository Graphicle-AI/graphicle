//! Waiting, for `graphicle sync`: for the store's write lock another process
//! holds ([`patiently`]), and with `--wait` for the graph and the links of
//! what was synced ([`complete`]).
use crate::db::params;
use crate::local::{self, Session};
use crate::store::{Store, one, rows, s};
use crate::{Error, Result, jobs, now};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const PAUSE: Duration = Duration::from_millis(500);

/// Who holds the store's write lock, as far as the store tells: on
/// PostgreSQL the process and how long its transaction has run, and on either
/// store the kinds of the jobs that are running, those of a memory namespace
/// left out. Never a project's name: the reader may not have access to it.
pub fn holder(store: &Store) -> String {
    let postgres = store.engine() == crate::db::Engine::Postgres;
    let session = if postgres {
        store
            .read(|db| {
                one(
                    db,
                    "SELECT a.application_name AS name,a.pid,\
                     CAST(extract(epoch FROM clock_timestamp()-a.xact_start) AS bigint) AS seconds \
                     FROM pg_locks l JOIN pg_stat_activity a ON a.pid=l.pid \
                     WHERE l.locktype='advisory' AND l.granted AND l.objsubid=1 \
                     AND l.database=(SELECT oid FROM pg_database WHERE datname=current_database()) \
                     AND ((l.classid::bigint << 32) | l.objid::bigint)=? LIMIT 1",
                    params![store.pool.lock_key],
                )
            })
            .ok()
            .flatten()
    } else {
        None
    };
    let running: Vec<String> = store
        .read(|db| {
            rows(
                db,
                "SELECT DISTINCT kind FROM am_jobs WHERE state='running' AND lease_until>=? AND memory_namespace IS NULL ORDER BY kind",
                params![now()],
            )
        })
        .unwrap_or_default()
        .iter()
        .map(|row| s(row, "kind").to_string())
        .collect();
    let mut text = match &session {
        Some(row) => {
            let name = match s(row, "name") {
                "" => "another graphicle process",
                name => name,
            };
            let seconds = row["seconds"].as_i64().unwrap_or(0).max(0);
            format!("{name} (database session {}, for {seconds} s)", row["pid"])
        }
        None => "another graphicle process".to_string(),
    };
    if !running.is_empty() {
        text.push_str(&format!(
            ", while a {} job runs",
            running.join(" job and a ")
        ));
    }
    text
}

/// Run `work`, and again while another process holds the store's write lock,
/// for at most `limit`: a single attempt gives up after the lock's own wait
/// (10 seconds, [`crate::db::DEFAULT_BUSY`]) with "database is locked". With
/// `say`, one line on standard error names the holder. `work` must be safe to
/// run again after a part of it was written, as a sync is: it replays what is
/// already there.
pub fn patiently<T>(
    store: &Store,
    limit: Duration,
    say: bool,
    work: impl FnMut() -> Result<T>,
) -> Result<T> {
    retry(|| holder(store), limit, say, work)
}

/// [`Store::open`] for a sync, waited for as [`patiently`] waits: opening a
/// SQLite store takes its write lock for a moment to bring it up to date.
/// `quiet`: the sync of a Git hook, which says nothing.
pub fn open(directory: &Path, quiet: bool) -> Result<Store> {
    let holder = || "another graphicle process".to_string();
    retry(holder, local::GRAPH_WAIT, !quiet, || Store::open(directory))
}

fn retry<T>(
    holder: impl Fn() -> String,
    limit: Duration,
    say: bool,
    mut work: impl FnMut() -> Result<T>,
) -> Result<T> {
    let started = Instant::now();
    loop {
        let error = match work() {
            Err(error) if jobs::busy(&error) => error,
            done => return done,
        };
        let holder = holder();
        if started.elapsed() >= limit {
            return Err(Error {
                status: axum::http::StatusCode::CONFLICT,
                message: format!(
                    "The store is still being written by {holder}, after a wait of {} seconds. Run the command again when it has finished ({})",
                    started.elapsed().as_secs(),
                    error.message
                ),
                provider_failure: None,
            });
        }
        if say {
            say_waiting(&holder);
        }
    }
}

/// Say, once in this process, that it waits for the store: a command that
/// waits to open it, then to write, then to build says one line.
pub(crate) fn say_waiting(holder: &str) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Ordering::Relaxed) {
        eprintln!("graphicle: the store is being written by {holder}; waiting for it...");
    }
}

/// `graphicle sync --wait`: return once the code graph of what was synced is
/// recorded and the workspace's imports are linked with it, in this process
/// or in another. Adds `links` to the sync's reply, and brings its `graph` up
/// to date. An error, also in the reply, when the graph or the links failed.
///
/// There is no time limit: work no process holds is run here, and a process
/// that holds it renews its lease or loses it.
pub fn complete(
    store: &Store,
    session: &Session,
    repository: &str,
    synced: &mut Value,
) -> Result<()> {
    let outcome = graph(store, session, repository, synced)
        .and_then(|()| links(store, session, repository))
        .map_err(|error| {
            Error::bad(format!(
                "{}; run graphicle sync --wait again",
                error.message.trim_end_matches('.')
            ))
        });
    // What other syncs left to this process while it linked. Not this sync's
    // links: its own outcome stands.
    if let Err(error) = jobs::run_waiting_links(store, &session.workspace) {
        eprintln!(
            "graphicle: a later change was not linked: {}",
            error.message
        );
    }
    match outcome {
        Ok(links) => {
            synced["links"] = links;
            Ok(())
        }
        Err(error) => {
            synced["links"] = json!({"status":"failed","error":error.message});
            Err(error)
        }
    }
}

fn graph(store: &Store, session: &Session, repository: &str, synced: &mut Value) -> Result<()> {
    let mut said = false;
    loop {
        match s(&synced["graph"], "status") {
            "built" | "current" => return Ok(()),
            _ => synced["graph"] = local::graph_report(store, session, repository)?,
        }
        match s(&synced["graph"], "status") {
            "built" | "current" => return Ok(()),
            // Queued covers a projection that failed and waits to be tried
            // again.
            "queued" | "running" => {
                if !said {
                    eprintln!("graphicle: waiting for the code graph...");
                    said = true;
                }
                std::thread::sleep(PAUSE);
                synced["graph"] = local::sync_graph(store, session, repository, false)?;
            }
            "failed" => return Err(Error::bad("The code graph was not built")),
            _ => {
                return Err(Error::bad(
                    "The code graph was not built: these files are no longer the project's current ones",
                ));
            }
        }
    }
}

/// Queue the workspace's `link` job, as the projection of `repository` does,
/// and return its id. As a sync is a request for its files' graph, waiting is
/// one for their links: a job that failed starts again.
fn request(store: &Store, session: &Session, repository: &str) -> Result<String> {
    let queued = patiently(store, Duration::MAX, true, || {
        store.authorized(&session.workspace, &session.capability, "read", |db, p| {
            let project = crate::store::repo(db, p, repository)?;
            let id = s(&project, "id");
            let episode = crate::graph_projection::current_episode(db, id)?;
            jobs::enqueue_link(db, id, p, &episode)
        })
    })?;
    Ok(s(&queued, "id").to_string())
}

/// The workspace's `link` jobs that wait or run now, or a new one when there
/// are none and the last failed or was cancelled. `link` jobs belong to no
/// memory namespace.
fn open_jobs(store: &Store, session: &Session, repository: &str) -> Result<BTreeSet<String>> {
    let (open, last) =
        store.authorized_read(&session.workspace, &session.capability, "read", |db, p| {
            let open = rows(
                db,
                "SELECT j.id FROM am_jobs j JOIN repo_projects r ON r.id=j.repository_id \
                 WHERE r.workspace_id=? AND j.memory_namespace IS NULL AND j.kind='link' \
                 AND j.state IN ('queued','retry','running')",
                [&p.workspace],
            )?;
            let last = one(
                db,
                "SELECT j.state FROM am_jobs j JOIN repo_projects r ON r.id=j.repository_id \
                 WHERE r.workspace_id=? AND j.memory_namespace IS NULL AND j.kind='link' \
                 ORDER BY j.updated_at DESC LIMIT 1",
                [&p.workspace],
            )?;
            Ok((open, last))
        })?;
    if open.is_empty() && last.is_some_and(|last| last["state"] != "complete") {
        return Ok(BTreeSet::from([request(store, session, repository)?]));
    }
    Ok(open.iter().map(|row| s(row, "id").to_string()).collect())
}

/// Wait for every `link` job of the workspace that waits or runs now
/// ([`open_jobs`]), and for those that finish their work, running here what
/// no other process runs. Jobs queued later cover later changes and are not
/// waited for.
fn links(store: &Store, session: &Session, repository: &str) -> Result<Value> {
    let started = Instant::now();
    let mut open = open_jobs(store, session, repository)?;
    let mut last = Value::Null;
    let mut finished = 0usize;
    let mut said = false;
    while !open.is_empty() {
        let mut owners = BTreeSet::new();
        // One job of a workspace runs at a time: the others wait for it.
        let mut running = false;
        for id in open.clone() {
            let Some(row) = store.read(|db| {
                one(
                    db,
                    "SELECT state,result,error,repository_id,lease_until FROM am_jobs WHERE id=? AND memory_namespace IS NULL",
                    params![id],
                )
            })?
            else {
                // Its project was deleted.
                open.remove(&id);
                continue;
            };
            match s(&row, "state") {
                "queued" | "retry" => {
                    owners.insert(s(&row, "repository_id").to_string());
                }
                // The process that ran it is gone: leasing finds that out.
                "running" if s(&row, "lease_until") < now().as_str() => {
                    owners.insert(s(&row, "repository_id").to_string());
                }
                "running" => running = true,
                "complete" => {
                    open.remove(&id);
                    finished += 1;
                    last = serde_json::from_str(s(&row, "result")).unwrap_or(Value::Null);
                    // What moved on while it ran is another job's: also of
                    // one seen finished here, as a finished job is queued
                    // again under its id.
                    if let Some(next) = last["followed_by"].as_str() {
                        open.insert(next.to_string());
                    }
                }
                // Its last attempt ended with the process that ran it: that
                // says nothing about the links, so they are asked for once
                // more.
                "failed" if s(&row, "error") == jobs::LEASE_EXPIRED => {
                    open.remove(&id);
                    open.insert(request(store, session, repository)?);
                }
                state => {
                    return Err(Error::bad(format!(
                        "The imports were not linked: the link job {state} ({})",
                        s(&row, "error")
                    )));
                }
            }
        }
        if open.is_empty() {
            break;
        }
        let mut ran = false;
        for owner in owners.iter().filter(|_| !running) {
            let leased = patiently(store, Duration::MAX, true, || {
                store.lease_job_of_kind(owner, "link")
            })?;
            if let Some(job) = leased {
                finish(store, &job, jobs::run_link(store, &job))?;
                ran = true;
            }
        }
        if !ran {
            if !said {
                eprintln!(
                    "graphicle: waiting for another graphicle process to link the imports..."
                );
                said = true;
            }
            std::thread::sleep(PAUSE);
        }
    }
    Ok(json!({
        "status": "linked",
        "jobs": finished,
        "edges": last["edges"],
        "unresolved": last["unresolved"],
        "seconds": started.elapsed().as_secs_f64(),
    }))
}

/// Finish a job run here, however long the lock takes: its lease is then
/// released rather than left to expire.
fn finish(store: &Store, job: &jobs::Job, result: Result<Value>) -> Result<()> {
    patiently(store, Duration::MAX, true, || {
        store.finish_job(
            job,
            match &result {
                Ok(value) => Ok(value.clone()),
                Err(error) => Err(Error {
                    status: error.status,
                    message: error.message.clone(),
                    provider_failure: None,
                }),
            },
        )
    })
}
