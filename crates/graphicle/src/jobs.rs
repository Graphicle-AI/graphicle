//! Leased, bounded jobs. Network calls never hold a SQLite transaction.
use crate::db::{Connection, params};
use crate::{Error, Result, digest, id, integer, now, string};
use crate::{
    memory, model,
    store::{self, Principal, Store, authorize_hash, decode, one, repo, rows, s},
};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::{
    Arc, LazyLock,
    atomic::{AtomicBool, Ordering},
};

// All work is serialized by repository unless both jobs explicitly opt into
// independent observer sources. Prefix intersection is conservative: even a
// newly ingested source cannot belong to both groups. Compare bytes, matching
// Rust's starts_with: the JSON texts are compared, each without its closing
// quote, which keeps the prefix relation of the strings themselves (JSON
// escapes each character on its own) and holds NUL characters, which
// PostgreSQL text cannot.
const RUNNING_CONFLICT: &str = r#"
EXISTS (
    SELECT 1 FROM am_jobs r
    WHERE r.repository_id=j.repository_id AND r.state='running'
    AND NOT coalesce(
        j.kind='observer_notes' AND r.kind='observer_notes'
        AND json_type(j.payload,'$.parallel_sources')='true'
        AND json_type(r.payload,'$.parallel_sources')='true'
        AND json_type(j.payload,'$.include')='array'
        AND json_type(r.payload,'$.include')='array'
        AND json_array_length(j.payload,'$.include')>0
        AND json_array_length(r.payload,'$.include')>0
        AND NOT EXISTS (
            SELECT 1 FROM json_each(j.payload,'$.include') a
            CROSS JOIN json_each(r.payload,'$.include') b
            WHERE starts_with(left(a.json, -1), left(b.json, -1))
               OR starts_with(left(b.json, -1), left(a.json, -1))
        ), false
    )
)"#;

/// [`RUNNING_CONFLICT`] for SQLite, which compares the values' bytes.
const SQLITE_RUNNING_CONFLICT: &str = r#"
EXISTS (
    SELECT 1 FROM am_jobs r
    WHERE r.repository_id=j.repository_id AND r.state='running'
    AND NOT coalesce(
        j.kind='observer_notes' AND r.kind='observer_notes'
        AND json_type(j.payload,'$.parallel_sources')='true'
        AND json_type(r.payload,'$.parallel_sources')='true'
        AND json_type(j.payload,'$.include')='array'
        AND json_type(r.payload,'$.include')='array'
        AND json_array_length(j.payload,'$.include')>0
        AND json_array_length(r.payload,'$.include')>0
        AND NOT EXISTS (
            SELECT 1 FROM json_each(j.payload,'$.include') a
            CROSS JOIN json_each(r.payload,'$.include') b
            WHERE substr(CAST(a.value AS BLOB),1,length(CAST(b.value AS BLOB)))=CAST(b.value AS BLOB)
               OR substr(CAST(b.value AS BLOB),1,length(CAST(a.value AS BLOB)))=CAST(a.value AS BLOB)
        ), 0
    )
)"#;

/// A `link` job's work is its whole workspace's, so it also waits while a
/// `link` job of another project of the workspace runs: two at once would each
/// do the same work. Leases that ran out are ended before a job is looked for,
/// so a process that died holds a workspace no longer than its lease.
const LINK_CONFLICT: &str = "(j.kind='link' AND EXISTS (\
     SELECT 1 FROM am_jobs r JOIN repo_projects t ON t.id=r.repository_id \
     WHERE r.kind='link' AND r.state='running' \
     AND t.workspace_id=(SELECT workspace_id FROM repo_projects WHERE id=j.repository_id)))";

/// The queries, `[SQLite, PostgreSQL]`.
static READY_JOB_QUERY: LazyLock<[String; 2]> = LazyLock::new(|| {
    [SQLITE_RUNNING_CONFLICT, RUNNING_CONFLICT].map(|conflict| format!(
        "SELECT kind FROM am_jobs j WHERE j.state IN ('queued','retry') AND j.not_before<=?1 AND j.kind NOT IN (SELECT value FROM json_each(?2)) AND NOT {conflict} AND NOT {LINK_CONFLICT} ORDER BY j.priority DESC,j.created_at LIMIT 1"
    ))
});

// ?5 is false when this program cannot sync provider permissions: then the
// sync of a connector in provider permission mode is left queued (as are
// `permissions` jobs, through the excluded kinds) for a program that can.
// ?6 lists the job kinds this program knows: a job of any other kind (queued
// by an extension this program lacks) is left queued for a program that runs
// it, and never hides known work behind the candidate cap.
// ?3 and ?4 ask for one kind of one project, ?7 for the `link` jobs of a
// workspace ([`Only`]).
static LEASE_JOB_QUERY: LazyLock<[String; 2]> = LazyLock::new(|| {
    [SQLITE_RUNNING_CONFLICT, RUNNING_CONFLICT].map(|conflict| format!(
        "SELECT j.*,p.workspace_id FROM am_jobs j JOIN repo_projects p ON p.id=j.repository_id WHERE j.state IN ('queued','retry') AND j.not_before<=?1 AND j.kind NOT IN (SELECT value FROM json_each(?2)) AND j.kind IN (SELECT value FROM json_each(?6)) AND (?3::text IS NULL OR (j.repository_id=?3 AND j.kind=?4)) AND (?7::text IS NULL OR (p.workspace_id=?7 AND j.kind='link')) AND (?5 OR j.kind!='connector' OR NOT EXISTS (SELECT 1 FROM am_connectors c WHERE c.repository_id=j.repository_id AND c.id=json_extract(j.payload,'$.connector_id') AND json_extract(c.config,'$.permission_mode')='provider')) AND NOT {conflict} AND NOT {LINK_CONFLICT} ORDER BY j.priority DESC,j.created_at LIMIT 100"
    ))
});

/// Digest of the code job results depend on, recorded in job payloads (a
/// queued workflow's replay key includes it). Only files of this crate and
/// the memory engine are hashed, never an extension's, so every edition
/// computes the same revision.
pub fn runtime_revision() -> &'static str {
    static REVISION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    REVISION.get_or_init(||digest(&json!({"version":env!("CARGO_PKG_VERSION"),"workflows":include_str!("workflows.rs"),"observer":include_str!("observer.rs"),"search":include_str!("search.rs"),"query":include_str!("query.rs"),"workflow_retrieval":include_str!("workflow_retrieval.rs"),"evidence":include_str!("evidence.rs"),"memory_evidence":include_str!("memory_evidence.rs"),"memory":include_str!("memory.rs"),"graph":include_str!("graph.rs"),"models":include_str!("model.rs"),"claims":include_str!("claims.rs"),"answer_review":include_str!("answer_review.rs"),"connectors":include_str!("connectors.rs"),"atlassian":include_str!("atlassian.rs"),"projection":include_str!("projection.rs"),"permissions":include_str!("permissions.rs"),"semantic_contract":include_str!("../../graphicle-memory/src/semantic.rs"),"retrieval":include_str!("../../graphicle-memory/src/retrieval.rs"),"packing":include_str!("../../graphicle-memory/src/packing.rs"),"ingest":include_str!("../../graphicle-memory/src/ingest.rs"),"text":include_str!("../../graphicle-memory/src/text.rs"),"core":graphicle_memory::structure::REVISION})))
}

#[derive(Clone)]
pub struct Job {
    pub id: String,
    pub repository: String,
    pub workspace: String,
    pub principal_hash: String,
    pub lease: String,
    pub kind: String,
    pub payload: Value,
}
/// Source work (connector syncs, permission refreshes and probes, and
/// extension kinds declared as source work): no model call, no pinned source
/// state.
pub fn source_task(kind: &str) -> bool {
    ["connector", "permissions", "connector_probe"].contains(&kind)
        || crate::extension::installed()
            .job_kind(kind)
            .is_some_and(|declared| declared.source)
}
/// The job kind of a provider-permission refresh. The core knows its name
/// (permission, job status) but leaves running it to an extension that
/// syncs provider permissions.
pub const PERMISSIONS: &str = "permissions";
/// What a job of a kind this program does not know waits for.
pub const UNKNOWN_KIND: &str = "Waiting for a Graphicle edition that runs this kind of job";
/// Why this program can never run a job of `kind` for `payload`'s connector:
/// an unsupported kind (see [`crate::archived`]), a kind it does not know
/// (queued by an edition with more extensions), or provider-permission work,
/// which needs an extension that syncs provider permissions. Such a job is
/// never leased here, so a program that can run it still finds it queued.
pub fn unavailable(
    db: &Connection,
    repository: &str,
    kind: &str,
    payload: &Value,
) -> Result<Option<String>> {
    if let Some(archived) = crate::archived::kind(kind) {
        return Ok(Some(archived.waiting()));
    }
    if permission(kind).is_err() {
        return Ok(Some(UNKNOWN_KIND.to_string()));
    }
    if crate::connectors::provider_permission_sync() {
        return Ok(None);
    }
    let provider = match kind {
        PERMISSIONS => true,
        "connector" => one(
            db,
            "SELECT 1 AS provider FROM am_connectors WHERE repository_id=? AND id=? AND json_extract(config,'$.permission_mode')='provider'",
            params![repository, s(payload, "connector_id")],
        )?
        .is_some(),
        _ => false,
    };
    Ok(provider.then(|| crate::connectors::PROVIDER_SYNC_UNAVAILABLE.to_string()))
}
/// Every job kind the core knows, with the permission its requester needs.
/// `permissions` is known by name; an extension that syncs provider
/// permissions runs it.
const KINDS: &[(&str, &str)] = &[
    ("connector", "admin"),
    (PERMISSIONS, "admin"),
    ("connector_probe", "admin"),
    ("reflect", "run"),
    ("embed", "run"),
    ("recall", "run"),
    ("basic", "run"),
    ("extract", "propose"),
    ("refresh", "propose"),
    ("project", "read"),
    ("link", "read"),
    (crate::observer::KIND, "propose"),
];
/// The kinds only the service queues ([`enqueue_projection`] and
/// [`enqueue_link`]): their payload is trusted when they run.
const INTERNAL_KINDS: &[&str] = &["project", "link"];
/// Whether `kind` is a job kind of the core.
pub fn core_kind(kind: &str) -> bool {
    KINDS.iter().any(|(name, _)| *name == kind)
}
/// The permission a job of `kind` needs: the core's kinds, then the job
/// kinds installed extensions declare. An unsupported kind has none: it is
/// refused with its archive folder.
pub fn permission(kind: &str) -> Result<&'static str> {
    if let Some(archived) = crate::archived::kind(kind) {
        return Err(Error::bad(archived.message()));
    }
    KINDS
        .iter()
        .find(|(name, _)| *name == kind)
        .map(|(_, permission)| *permission)
        .or_else(|| {
            crate::extension::installed()
                .job_kind(kind)
                .map(|declared| declared.permission)
        })
        .ok_or_else(|| Error::bad("Unknown workflow"))
}
/// Every job kind this program knows: the core's and the installed
/// extensions' declared kinds, never an unsupported one.
fn known_kinds() -> Vec<&'static str> {
    KINDS
        .iter()
        .map(|(name, _)| *name)
        .chain(crate::extension::installed().job_kinds())
        .filter(|kind| crate::archived::kind(kind).is_none())
        .collect()
}

/// The `input_hash` of the one `project` job per head-set episode.
pub fn projection_input_hash(episode: &str) -> String {
    digest(&json!({"kind":"project","episode":episode}))
}

/// The state of the projection of `episode`, a head set of `repository`,
/// over every `project` job queued for it: the sync's own job and any retry
/// of it, which has an input hash of its own. `running`
/// while one runs, else `queued` while one waits (queued or retry), else
/// `failed` when the newest one failed, else `none`: no job, a job that
/// finished without recording the head set (the heads had moved on), or a
/// cancelled one. Nothing will then project it until the next sync.
pub fn projection_state(db: &Connection, repository: &str, episode: &str) -> Result<&'static str> {
    let states: Vec<String> = rows(
        db,
        "SELECT state FROM am_jobs WHERE repository_id=? AND kind='project' AND json_extract(payload,'$.episode')=? ORDER BY created_at DESC,rowid DESC",
        params![repository, episode],
    )?
    .iter()
    .map(|row| s(row, "state").to_string())
    .collect();
    Ok(if states.iter().any(|state| state == "running") {
        "running"
    } else if states
        .iter()
        .any(|state| state == "queued" || state == "retry")
    {
        "queued"
    } else if states.first().is_some_and(|state| state == "failed") {
        "failed"
    } else {
        "none"
    })
}

/// Queue a graph projection of the repository's current head set, labelled
/// with the commit identity when the sync metadata carries one. One job per
/// head-set episode: re-committing identical content replays the existing job.
/// A sync is a request for the head set's graph, so while the
/// episode is not recorded it gives that job a fresh start when it failed,
/// was cancelled or finished as a skip, and lets one that waits to retry run
/// at once. A restarted job runs as the syncing principal, and so does a
/// waiting one whose principal can no longer read the project (a revoked or
/// expired key would have it cancelled when leased).
pub fn enqueue_projection(
    db: &Connection,
    repository: &str,
    p: &Principal,
    snapshot: &str,
    metadata: &Value,
) -> Result<Value> {
    let episode = crate::graph_projection::current_episode(db, repository)?;
    let mut labels: Vec<String> = Vec::new();
    for key in ["commit", "commit_sha", "sha", "revision", "ref"] {
        if let Some(label) = metadata[key]
            .as_str()
            .filter(|v| !v.is_empty() && v.len() <= 128)
            && !labels.contains(&label.to_string())
        {
            labels.push(label.to_string());
        }
    }
    if !snapshot.is_empty() && !labels.contains(&snapshot.to_string()) {
        labels.push(snapshot.to_string());
    }
    let input_hash = projection_input_hash(&episode);
    if let Some(mut existing) = one(
        db,
        "SELECT id,state,result,payload,principal_hash FROM am_jobs WHERE repository_id=? AND kind='project' AND input_hash=?",
        params![repository, input_hash],
    )? {
        // Fold in any new label so a later commit of identical content is still named.
        decode(&mut existing, "payload")?;
        let mut payload = existing["payload"].clone();
        let mut known: Vec<String> = payload["labels"]
            .as_array()
            .map(|l| {
                l.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let mut grew = false;
        let mut state = existing["state"].clone();
        for label in &labels {
            if !known.contains(label) {
                known.push(label.clone());
                grew = true;
            }
        }
        if grew {
            payload["labels"] = json!(known);
            db.execute(
                "UPDATE am_jobs SET payload=?,updated_at=? WHERE id=?",
                params![payload.to_string(), now(), s(&existing, "id")],
            )?;
        }
        if crate::graph_projection::is_recorded(db, repository, &episode)? {
            // A sync back to a recorded head set queues no
            // projection, so the live-symbol table follows it here. A
            // failure only leaves the table behind, which the symbol check
            // reads as `projection_pending`; the sync goes on.
            let _ = crate::symbols::ensure(db, repository, &episode);
            // Nor does a projection then queue the workspace's links.
            crate::import_links::enqueue_when_behind(db, repository, p, &episode)?;
            if grew {
                // The episode already exists; attach the new labels directly.
                for label in &labels {
                    crate::graph_projection::label_episode(
                        db,
                        &p.workspace,
                        repository,
                        label,
                        &episode,
                    )?;
                }
            }
        } else {
            // The principal a waiting job keeps: its own while it can still
            // read the project, else this sync's, so that leasing it does not
            // cancel it ("Credential unavailable") and leave the head set
            // without its episode for good.
            let waiting_principal = || -> Result<String> {
                let original = s(&existing, "principal_hash");
                let readable = authorize_hash(db, &p.workspace, original, permission("project")?)
                    .and_then(|principal| {
                        crate::graph_projection::repo_readable(db, &principal, repository)
                    })
                    .unwrap_or(false);
                Ok(if readable {
                    original.to_string()
                } else {
                    p.hash.clone()
                })
            };
            match s(&existing, "state") {
                // A sync is a request for its head set's graph. A
                // job that failed or was cancelled starts again with a fresh
                // budget, and one that finished as a skip (the head set had
                // moved on before it ran) runs again, with every label, now the
                // tree is current again. It runs as this sync's principal.
                "failed" | "cancelled" | "complete" => {
                    db.execute(
                        "UPDATE am_jobs SET state='queued',attempt=0,not_before=?,updated_at=?,error=NULL,lease_token=NULL,lease_until=NULL,principal_hash=? WHERE id=?",
                        params![now(), now(), p.hash, s(&existing, "id")],
                    )?;
                    state = json!("queued");
                }
                // One that waits to retry may run at once.
                "retry" => {
                    db.execute(
                        "UPDATE am_jobs SET not_before=?,updated_at=?,principal_hash=? WHERE id=?",
                        params![now(), now(), waiting_principal()?, s(&existing, "id")],
                    )?;
                }
                "queued" => {
                    let principal = waiting_principal()?;
                    if principal != s(&existing, "principal_hash") {
                        db.execute(
                            "UPDATE am_jobs SET updated_at=?,principal_hash=? WHERE id=?",
                            params![now(), principal, s(&existing, "id")],
                        )?;
                    }
                }
                _ => {}
            }
        }
        return Ok(
            json!({"id":existing["id"],"state":state,"kind":"project","episode":episode,"replayed":true}),
        );
    }
    let job_id = id();
    let stamp = now();
    let repository_row = repo(db, p, repository)?;
    let source_state = memory::state(&memory::documents(db, &repository_row, p)?);
    let payload = json!({"kind":"project","episode":episode,"labels":labels,"snapshot":snapshot,"runtime_revision":runtime_revision(),"source_state":source_state});
    let encoded = payload.to_string();
    crate::ingestion::check_queue_bytes(
        db,
        repository,
        encoded.len(),
        crate::ingestion::DEFAULT_QUEUED_BYTES,
    )?;
    // Background derivation: never ahead of work a caller is waiting on.
    db.execute(
        "INSERT INTO am_jobs(id,repository_id,kind,input_hash,payload,principal_hash,state,priority,max_attempts,not_before,created_at,updated_at) VALUES(?,?,'project',?,?,?,'queued',-1,3,?,?,?)",
        params![job_id, repository, input_hash, encoded, p.hash, stamp, stamp, stamp],
    )?;
    store::event(
        db,
        repository,
        "workflow_queued",
        json!({"id":job_id,"kind":"project","episode":episode}),
    )?;
    Ok(json!({"id":job_id,"state":"queued","kind":"project","episode":episode,"replayed":false}))
}

/// How often a running `project` job renews its 240 s lease: a projection that
/// takes longer than the lease is then neither failed by its own lease check
/// nor taken over by another process.
pub const LEASE_HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(60);

/// How often a running `link` job renews its lease, besides at every project
/// it writes. A sync that finds one running waits for a sign that its process
/// lives ([`behind_a_link`]), so this is about how long it waits for it.
pub const LINK_HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long the process of a `link` job may give no sign of life before a sync
/// that waits behind it takes it for dead ([`behind_a_link`]): longer than
/// the releases up to 0.1.28 take between two, a minute.
const LINK_SILENCE: std::time::Duration = std::time::Duration::from_secs(75);

/// How long a lease lasts unless it is renewed.
const LEASE: std::time::Duration = std::time::Duration::from_secs(240);

/// When a lease taken or renewed now runs out.
fn lease_end() -> String {
    (chrono::Utc::now() + LEASE).to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

/// How long a lease beat waits for the store's write lock: longer than a
/// SQLite checkpoint holds it ([`crate::db::CHECKPOINT_WAIT`]).
const BEAT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
/// How soon a beat that could not renew the lease tries again.
const BEAT_RETRY: std::time::Duration = std::time::Duration::from_secs(5);

/// Run `work` while a thread renews `job`'s lease every `every` ([`renew`]:
/// only while the job is still `running` under this lease, so a job that was
/// cancelled or taken over is left alone). A beat waits up to [`BEAT_WAIT`]
/// for the write lock; one that still finds the store busy is tried again
/// after [`BEAT_RETRY`], so a store that is busy at a few beats does not let
/// the lease expire and another process build the same graph again.
/// Returns once `work` has returned and the heartbeat has stopped (after at
/// most [`BEAT_WAIT`] more, when a beat is waiting for the lock).
pub fn with_lease_heartbeat<T>(
    store: &Store,
    job: &Job,
    every: std::time::Duration,
    work: impl FnOnce() -> T,
) -> T {
    let (done, beats) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let mut wait = every;
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = beats.recv_timeout(wait) {
                let renewed = store
                    .connect()
                    .and_then(|db| {
                        db.busy_timeout(BEAT_WAIT)?;
                        renew(&db, job)
                    })
                    .is_ok();
                wait = if renewed {
                    every
                } else {
                    every.min(BEAT_RETRY)
                };
            }
        });
        let value = work();
        drop(done);
        value
    })
}

pub async fn with_lease_heartbeat_async<F, T>(
    store: &Store,
    job: &Job,
    every: std::time::Duration,
    work: F,
) -> T
where
    F: std::future::Future<Output = T>,
{
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
    let beat_store = store.clone();
    let beat_job = job.clone();
    let handle = tokio::spawn(async move {
        let mut wait = every;
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                _ = tokio::time::sleep(wait) => {}
            }
            let store_for_tick = beat_store.clone();
            let job_for_tick = beat_job.clone();
            let renewed = tokio::task::spawn_blocking(move || {
                store_for_tick
                    .connect()
                    .and_then(|db| {
                        db.busy_timeout(BEAT_WAIT)?;
                        renew(&db, &job_for_tick)
                    })
                    .is_ok()
            })
            .await
            .unwrap_or(false);
            wait = if renewed {
                every
            } else {
                every.min(BEAT_RETRY)
            };
        }
    });
    struct AbortOnDrop(Option<tokio::task::AbortHandle>);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            if let Some(handle) = self.0.take() {
                handle.abort();
            }
        }
    }
    let mut guard = AbortOnDrop(Some(handle.abort_handle()));
    let value = work.await;
    let _ = stop_tx.send(());
    guard.0.take();
    let _ = handle.await;
    value
}

/// Execute a `project` job: build (or replay) the episode for the head set
/// recorded at enqueue time and attach its labels. Skips when the head set
/// moved on — the newer commit queued its own projection. The job's lease
/// is renewed while it runs ([`with_lease_heartbeat`]).
pub fn run_projection(store: &Store, job: &Job) -> Result<Value> {
    with_lease_heartbeat(store, job, LEASE_HEARTBEAT, || {
        contained("Building the code graph", || project_job(store, job))
    })
}

/// `work`, a panic in it told as an error: what one file or project makes a
/// library do ends neither this process nor the work beside it.
pub(crate) fn contained<T>(what: &str, work: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|_| {
        Err(Error::bad(format!(
            "{what} stopped at something Graphicle could not read; please report it"
        )))
    })
}

fn project_job(store: &Store, job: &Job) -> Result<Value> {
    let expected = s(&job.payload, "episode").to_string();
    let labels: Vec<String> = job.payload["labels"]
        .as_array()
        .map(|l| {
            l.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let scope = |db: &Connection| -> Result<(Principal, String, String)> {
        let row = one(
            db,
            "SELECT state,lease_token,lease_until FROM am_jobs WHERE id=?",
            [&job.id],
        )?
        .ok_or_else(|| Error::conflict("Job was removed"))?;
        if row["state"] != "running"
            || s(&row, "lease_token") != job.lease
            || s(&row, "lease_until") < now().as_str()
        {
            return Err(Error::conflict("Job lease expired or was cancelled"));
        }
        let p = authorize_hash(db, &job.workspace, &job.principal_hash, "read")?;
        let identifier = s(&repo(db, &p, &job.repository)?, "id").to_string();
        let current = crate::graph_projection::current_episode(db, &identifier)?;
        Ok((p, identifier, current))
    };
    let skipped = |current: &str| json!({"skipped":true,"reason":"head set changed before projection","episode":expected,"current_episode":current});
    // Build outside any DB read/write transaction: extraction never holds
    // a pooled connection or snapshot across multi-minute tree-sitter parses.
    let identifier = match store.read(|db| {
        let (_, identifier, current) = scope(db)?;
        if current != expected {
            return Ok(Err(current));
        }
        Ok(Ok(identifier))
    })? {
        Ok(identifier) => identifier,
        Err(current) => return Ok(skipped(&current)),
    };
    let built = crate::graph_projection::prebuild_store(store, &identifier)?;
    store.transaction(|db| {
        let (p, identifier, current) = scope(db)?;
        let identifier = identifier.as_str();
        if current != expected {
            return Ok(skipped(&current));
        }
        let info = crate::graph_projection::project_prebuilt(db, identifier, &p, built)?;
        for label in &labels {
            crate::graph_projection::label_episode(
                db,
                &p.workspace,
                identifier,
                label,
                &info.episode,
            )?;
        }
        let mut out = serde_json::to_value(&info)?;
        out["labels"] = json!(labels);
        // Cross-repository import linkage follows every projection as its own
        // `link` job so the workspace's `gf_cross_edges` track the new episode
        // without extending the projection transaction; a failure to queue it
        // must not fail the projection itself.
        out["cross_repo_link"] = match enqueue_link(db, identifier, &p, &info.episode) {
            Ok(queued) => queued,
            Err(error) => json!({"error": error.message}),
        };
        // Work extensions queue after a projection, which the projection
        // drain runs next. Listed only when an
        // extension queued something, so Core's result is unchanged.
        let followed =
            crate::extension::installed().after_projection(db, &p, identifier, &info.episode);
        if !followed.is_empty() {
            out["after_projection"] = json!(followed);
        }
        // Bound the per-episode by-products (coverage, closed cross edges,
        // unresolved calls) to the configured retention; never nodes/edges.
        // A trim that removed rows is receipted like any other deletion.
        let retention = crate::retention::Retention::from_env();
        out["retention"] = match crate::retention::apply(db, identifier, &retention) {
            Ok(applied) => {
                let removed = applied["deleted"].clone();
                let any = removed
                    .as_object()
                    .is_some_and(|counts| counts.values().any(|n| n.as_u64().unwrap_or(0) > 0));
                if any {
                    let signed = crate::retention::remaining(db, identifier, &retention).and_then(
                        |remaining| {
                            crate::deletion::rows_receipt(
                                db,
                                &p,
                                identifier,
                                "retention.graph",
                                "graph_by_products",
                                json!({"retention": retention, "trigger": "projection"}),
                                removed.clone(),
                                &[],
                                remaining,
                                false,
                            )
                        },
                    );
                    out["retention_receipt"] = match signed {
                        Ok(receipt) => receipt["id"].clone(),
                        Err(error) => json!({"error": error.message}),
                    };
                }
                removed
            }
            Err(error) => json!({"error": error.message}),
        };
        Ok(out)
    })
}

/// Whose key a `link` job that already stands runs with when `p` asks for the
/// links again: its own, unless that key is gone, or cannot read every project
/// of the workspace while `p` can. Only a pass that reads every project stores
/// links.
fn link_principal(db: &Connection, p: &Principal, own: &str) -> Result<String> {
    let reads_all = |principal: &Principal| -> Result<bool> {
        for project in rows(
            db,
            "SELECT id FROM repo_projects WHERE workspace_id=?",
            [&p.workspace],
        )? {
            if !crate::graph_projection::repo_readable(db, principal, s(&project, "id"))? {
                return Ok(false);
            }
        }
        Ok(true)
    };
    let keep = match authorize_hash(db, &p.workspace, own, permission("link")?) {
        Ok(principal) => reads_all(&principal)? || !reads_all(p)?,
        Err(_) => false,
    };
    Ok(if keep {
        own.to_string()
    } else {
        p.hash.clone()
    })
}

/// Queue one cross-repository `link` run for the workspace after `episode`
/// of `repository` was recorded, or after a connector sync or import changed
/// its documents. Idempotent per workspace: a `link`
/// job that is still waiting (queued or retry) covers every later change
/// too, so it is replayed instead of duplicated; a job already running is
/// *not* reused, because its pass may have read the store before this
/// change. A running job with this very input (a connector sync leaves the
/// episode as it was) gets a follow-up job of its own, which waits for it.
///
/// A job that serves this request too runs as whoever reads more of the
/// workspace ([`link_principal`]).
pub fn enqueue_link(
    db: &Connection,
    repository: &str,
    p: &Principal,
    episode: &str,
) -> Result<Value> {
    if let Some(waiting) = one(
        db,
        "SELECT j.id,j.state,j.principal_hash FROM am_jobs j JOIN repo_projects r ON r.id=j.repository_id \
         WHERE r.workspace_id=? AND j.kind='link' AND j.state IN ('queued','retry') ORDER BY j.created_at LIMIT 1",
        [&p.workspace],
    )? {
        let principal = link_principal(db, p, s(&waiting, "principal_hash"))?;
        if principal != s(&waiting, "principal_hash") {
            db.execute(
                "UPDATE am_jobs SET principal_hash=? WHERE id=? AND memory_namespace IS NULL",
                params![principal, s(&waiting, "id")],
            )?;
        }
        return Ok(
            json!({"id":waiting["id"],"state":waiting["state"],"kind":"link","replayed":true}),
        );
    }
    let mut input =
        json!({"kind":"link","workspace":p.workspace,"trigger":repository,"episode":episode});
    let stamp = now();
    let mut follows = None;
    // At most two rounds: a job with this input, then its follow-up, which
    // cannot be running while the first is (one job runs per project).
    for _ in 0..2 {
        let input_hash = digest(&input);
        let Some(existing) = one(
            db,
            "SELECT id,state,principal_hash FROM am_jobs WHERE repository_id=? AND kind='link' AND input_hash=?",
            params![repository, input_hash],
        )?
        else {
            break;
        };
        if existing["state"] == "running" {
            follows = Some(s(&existing, "id").to_string());
            input["after"] = existing["id"].clone();
            continue;
        }
        db.execute(
            "UPDATE am_jobs SET state='queued',not_before=?,updated_at=?,error=NULL,attempt=0,principal_hash=? WHERE id=?",
            params![
                stamp,
                stamp,
                link_principal(db, p, s(&existing, "principal_hash"))?,
                s(&existing, "id")
            ],
        )?;
        return Ok(json!({"id":existing["id"],"state":"queued","kind":"link","replayed":true}));
    }
    let input_hash = digest(&input);
    let job_id = id();
    let mut payload = json!({"kind":"link","workspace":p.workspace,"trigger":repository,"episode":episode,"runtime_revision":runtime_revision()});
    if let Some(running) = &follows {
        payload["after"] = json!(running);
    }
    db.execute(
        "INSERT INTO am_jobs(id,repository_id,kind,input_hash,payload,principal_hash,state,priority,max_attempts,not_before,created_at,updated_at) VALUES(?,?,'link',?,?,?,'queued',-1,3,?,?,?)",
        params![job_id, repository, input_hash, payload.to_string(), p.hash, stamp, stamp, stamp],
    )?;
    store::event(
        db,
        repository,
        "workflow_queued",
        json!({"id":job_id,"kind":"link","episode":episode}),
    )?;
    Ok(json!({"id":job_id,"state":"queued","kind":"link","replayed":false}))
}

/// Execute a `link` job: resolve imports between every readable, projected
/// repository of the workspace and persist `gf_cross_edges` /
/// `gf_cross_unresolved` (idempotent for unchanged episode pairs), then
/// recompute the documents' mention links to code symbols
/// ([`crate::doc_links::relink`]), whose summary is
/// the result's `documents`. A failure of the document step is reported
/// there and leaves the import links in place; a failure of the import step
/// still fails the job, after the document step has run. The job's lease is
/// renewed while it waits for the store and runs.
pub fn run_link(store: &Store, job: &Job) -> Result<Value> {
    with_lease_heartbeat(store, job, LINK_HEARTBEAT, || {
        contained("Linking", || link_job(store, job))
    })
}

/// The job still holds its lease (checked inside a write transaction).
pub(crate) fn leased(db: &Connection, job: &Job) -> Result<()> {
    let row = one(
        db,
        "SELECT state,lease_token,lease_until FROM am_jobs WHERE id=?",
        [&job.id],
    )?
    .ok_or_else(|| Error::conflict("Job was removed"))?;
    if row["state"] != "running"
        || s(&row, "lease_token") != job.lease
        || s(&row, "lease_until") < now().as_str()
    {
        return Err(Error::conflict("Job lease expired or was cancelled"));
    }
    Ok(())
}

fn link_job(store: &Store, job: &Job) -> Result<Value> {
    // Abort immediately if the import step failed due to lease expiry or
    // credential/authorization denial so doc_links::relink does not
    // scan the workspace needlessly. Otherwise, let doc_links::relink run so
    // a single unreadable graph leaves other projects' documents linking.
    let imports = contained("Linking the projects", || {
        crate::import_links::run(store, job)
    });
    if let Err(error) = &imports
        && matches!(
            error.status,
            axum::http::StatusCode::CONFLICT
                | axum::http::StatusCode::FORBIDDEN
                | axum::http::StatusCode::UNAUTHORIZED
        )
    {
        return imports;
    }
    let documents = match contained("Linking the documents", || {
        crate::doc_links::relink(store, &job.workspace, &job.principal_hash, |db| {
            leased(db, job)
        })
    }) {
        Ok(summary) => summary,
        Err(error)
            if matches!(
                error.status,
                axum::http::StatusCode::CONFLICT
                    | axum::http::StatusCode::FORBIDDEN
                    | axum::http::StatusCode::UNAUTHORIZED
            ) =>
        {
            return Err(error);
        }
        Err(error) => json!({"error": error.message}),
    };
    let mut result = imports?;
    result["documents"] = documents;
    Ok(result)
}

/// The `link` job that runs while a ready one of `repository` waits behind it
/// in the same workspace: its id and when its lease runs out.
fn link_ahead(db: &Connection, repository: &str) -> Result<Option<(String, String)>> {
    Ok(one(
        db,
        "SELECT r.id,r.lease_until FROM am_jobs j JOIN repo_projects p ON p.id=j.repository_id \
         JOIN repo_projects t ON t.workspace_id=p.workspace_id JOIN am_jobs r ON r.repository_id=t.id \
         WHERE j.repository_id=?1 AND j.kind='link' AND j.state IN ('queued','retry') AND j.not_before<=?2 \
         AND r.kind='link' AND r.state='running' AND r.lease_until IS NOT NULL ORDER BY r.id LIMIT 1",
        params![repository, now()],
    )?
    .map(|row| (s(&row, "id").to_string(), s(&row, "lease_until").to_string())))
}

/// Whether to ask again for a `link` job of `repository` that was not to be
/// had. One that waits behind a running `link` job is left to the process
/// that runs it, which takes what waits when it has finished
/// ([`run_waiting_links`]), but only once that process has shown that it
/// lives: it renewed its lease, or it finished. One that was killed leaves its
/// lease behind, and this process may be the only one there is, so after
/// `silence` without a sign of life it ends that lease and does the work
/// itself. Should the other process live after all, it finds its lease gone
/// at its next write and stops.
fn behind_a_link(
    store: &Store,
    repository: &str,
    stopped: &dyn Fn() -> bool,
    say: bool,
    silence: std::time::Duration,
) -> Result<bool> {
    const LOOK: std::time::Duration = std::time::Duration::from_millis(250);
    let started = std::time::Instant::now();
    let mut seen: Option<(String, String)> = None;
    let mut said = false;
    loop {
        let Some(ahead) = store.read(|db| link_ahead(db, repository))? else {
            // It ended while this process watched: its own process may have
            // taken the waiting job, which the next lease finds out.
            return Ok(seen.is_some());
        };
        if ahead.1.as_str() < now().as_str() {
            return Ok(true);
        }
        match &seen {
            Some(first) if *first != ahead => {
                if say {
                    eprintln!(
                        "graphicle: another graphicle process is linking this workspace and links this change next (graphicle sync --wait waits for it)"
                    );
                }
                return Ok(false);
            }
            Some(_) => {}
            None => seen = Some(ahead),
        }
        if stopped() {
            return Ok(false);
        }
        if started.elapsed() > silence
            && let Some((job, lease)) = &seen
        {
            // Only the lease seen all the while: a renewed one stays.
            when_free(store, || {
                store.transaction(|db| {
                    Ok(db.execute(
                        "UPDATE am_jobs SET lease_until=? WHERE id=? AND memory_namespace IS NULL AND kind='link' AND state='running' AND lease_until=?",
                        params![now(), job, lease],
                    )?)
                })
            })?;
            return Ok(true);
        }
        if say && !said && started.elapsed() > LINK_HEARTBEAT + BEAT_WAIT {
            eprintln!(
                "graphicle: waiting for another graphicle process to link the imports, or for {} seconds without a sign of life from it...",
                silence.as_secs()
            );
            said = true;
        }
        std::thread::sleep(LOOK);
    }
}

/// Run a leased `link` job here and finish it, however long the store is busy
/// (within [`crate::local::GRAPH_WAIT`]): a job left running would hold the
/// workspace until its lease ends. Returns its summary for a drain.
fn link_here(store: &Store, job: &Job) -> Result<Value> {
    let result = crate::phase::phase("job_link", || run_link(store, job));
    let summary = match &result {
        Ok(value) => {
            json!({"job":job.id,"kind":"link","ok":true,"edges":value["edges"],"unresolved":value["unresolved"]})
        }
        Err(error) => json!({"job":job.id,"kind":"link","ok":false,"error":error.message}),
    };
    when_free(store, || {
        let result = match &result {
            Ok(value) => Ok(value.clone()),
            Err(error) => Err(Error {
                status: error.status,
                message: error.message.clone(),
                provider_failure: None,
            }),
        };
        store.finish_job(job, result)
    })?;
    Ok(summary)
}

/// `work`, again while another process writes the store.
fn when_free<T>(store: &Store, work: impl FnMut() -> Result<T>) -> Result<T> {
    crate::sync_wait::patiently(store, crate::local::GRAPH_WAIT, false, work)
}

/// Run the `link` jobs of `workspace` that wait while no process links it.
/// Every process that ran a `link` job and may then end calls this: a sync
/// that came in meanwhile left its own to it ([`behind_a_link`]). Returns one
/// summary per job, as [`drain_projection`] does.
pub fn run_waiting_links(store: &Store, workspace: &str) -> Result<Vec<Value>> {
    let mut results = Vec::new();
    while let Some(job) = when_free(store, || store.lease_link(workspace))? {
        results.push(link_here(store, &job)?);
    }
    Ok(results)
}

/// Run `repository`'s waiting graph work in this
/// process, as a worker would. First every ready `project` job, then the
/// `link` jobs they queued (a workspace keeps one waiting `link` job, which
/// may belong to another of its projects), then the jobs of the kinds
/// extensions declare to follow projections
/// ([`crate::extension::JobKind::after_projection`]). `graphicle sync`, `mcp`,
/// `ask`, `run --wait` and `pr` call it; a query never does.
///
/// Leases make it safe beside a worker or another drain: a job another
/// process holds is left to it and never run twice. A `link` job behind one
/// that another process runs is left to that process ([`behind_a_link`]), and
/// a drain that ran one takes what others left to it. Returns one summary per
/// job run (`{job, kind, ok, ...}`). A `project` job that fails ends the
/// drain with its error; the job is set to retry or failed as a worker sets
/// it.
pub fn drain_projection(store: &Store, repository: &str) -> Result<Vec<Value>> {
    drain_projection_until(store, repository, None)
}

/// [`drain_projection`] that also stops between jobs once `stop` is set
/// (`graphicle mcp` sets it when its client disconnects). After a `link` job
/// it still runs those other processes left to it.
pub fn drain_projection_until(
    store: &Store,
    repository: &str,
    stop: Option<&AtomicBool>,
) -> Result<Vec<Value>> {
    drain(store, repository, stop, false, true)
}

/// [`drain_projection_until`] with explicit control over whether workspace-wide
/// `link` jobs are drained locally (`drain_links`). When `false` (`sync
/// --no-link`, `GRAPHICLE_NO_LINK_DRAIN=1`), `project` jobs still run and
/// enqueue the workspace `link` job, leaving a dedicated worker to run it.
pub fn drain_projection_options(
    store: &Store,
    repository: &str,
    stop: Option<&AtomicBool>,
    drain_links: bool,
) -> Result<Vec<Value>> {
    drain(store, repository, stop, false, drain_links)
}

/// [`drain_projection`]; with `say`, it tells on standard error when another
/// process links the workspace.
pub(crate) fn drain_projection_telling(
    store: &Store,
    repository: &str,
    say: bool,
) -> Result<Vec<Value>> {
    drain(store, repository, None, say, true)
}

fn drain(
    store: &Store,
    repository: &str,
    stop: Option<&AtomicBool>,
    say: bool,
    drain_links: bool,
) -> Result<Vec<Value>> {
    let stopped = || stop.is_some_and(|flag| flag.load(Ordering::Relaxed));
    let mut results = Vec::new();
    // Projects whose `link` jobs run here: this one, and the owner of each
    // waiting `link` job a projection replayed.
    let mut linked = vec![repository.to_string()];
    while !stopped() {
        let Some(job) = store.lease_job_of_kind(repository, "project")? else {
            break;
        };
        let result = crate::phase::phase("job_project", || run_projection(store, &job));
        let (summary, link) = match &result {
            Ok(value) => (
                json!({"job":job.id,"kind":"project","ok":true,"labels":value["labels"]}),
                value["cross_repo_link"]["id"].as_str().map(str::to_string),
            ),
            Err(error) => (
                json!({"job":job.id,"kind":"project","ok":false,"error":error.message}),
                None,
            ),
        };
        let failed = result.as_ref().err().map(|error| error.message.clone());
        // Finish the job before anything else can fail, so its lease is
        // released rather than left to expire.
        store.finish_job(&job, result)?;
        results.push(summary);
        if let Some(error) = failed {
            return Err(Error::bad(format!("Graph projection failed: {error}")));
        }
        if drain_links
            && let Some(link) = link
            && let Some(owner) = store.read(|db| {
                Ok(
                    one(db, "SELECT repository_id FROM am_jobs WHERE id=?", [&link])?
                        .map(|row| s(&row, "repository_id").to_string()),
                )
            })?
            && !linked.contains(&owner)
        {
            linked.push(owner);
        }
    }
    let mut workspace = None;
    if drain_links {
        for owner in &linked {
            while !stopped() {
                let Some(job) = when_free(store, || store.lease_job_of_kind(owner, "link"))? else {
                    if behind_a_link(store, owner, &stopped, say, LINK_SILENCE)? {
                        continue;
                    }
                    break;
                };
                results.push(link_here(store, &job)?);
                workspace = Some(job.workspace);
            }
        }
    }
    if let Some(workspace) = workspace {
        results.extend(run_waiting_links(store, &workspace)?);
    }
    let kinds = crate::extension::installed().post_projection_kinds();
    if !kinds.is_empty() && !stopped() {
        // Post-projection kinds make no model call (`JobKind::after_projection`).
        let worker = Worker::new(store.clone(), model::Config::default())?;
        for kind in kinds {
            while !stopped() {
                let Some(job) = store.lease_job_of_kind(repository, kind)? else {
                    break;
                };
                let result = run_on_own_runtime(&worker, &job);
                results.push(match &result {
                    Ok(_) => json!({"job":job.id,"kind":kind,"ok":true}),
                    Err(error) => {
                        json!({"job":job.id,"kind":kind,"ok":false,"error":error.message})
                    }
                });
                store.finish_job(&job, result)?;
            }
        }
    }
    Ok(results)
}

/// Whether `error` is SQLite's busy or locked error: another connection
/// held the write lock past the store's busy timeout (10 s). The store is
/// busy with another writer, such as another process persisting a large
/// projection; the work itself did not fail. The storage
/// error keeps only SQLite's text, in its two forms.
pub fn busy(error: &Error) -> bool {
    let message = error.message.to_ascii_lowercase();
    [
        "database is locked",
        "database table is locked",
        "database file is locked",
        "table in the database is locked",
    ]
    .iter()
    .any(|text| message.contains(text))
}

/// Run a leased job through [`crate::workflows::execute`] on a thread of its
/// own with a current-thread runtime, so synchronous callers and callers
/// inside the program's runtime can both wait for it.
fn run_on_own_runtime(worker: &Worker, job: &Job) -> Result<Value> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(crate::workflows::execute(worker, job))
            })
            .join()
            .unwrap_or_else(|_| Err(Error::bad("A job that follows the projection panicked")))
    })
}
#[track_caller]
pub fn guarded<T>(
    store: &Store,
    job: &Job,
    f: impl FnOnce(&Connection, &Principal, &Value) -> Result<T>,
) -> Result<T> {
    store.transaction(|db| {
        let (p, repository) = still_valid(db, job)?;
        if db.engine() == crate::db::Engine::Postgres
            && let Some(namespace) = p.memory_scope().bind()
        {
            crate::store::lock_namespace_for_write(db, &job.workspace, namespace)?;
            let (p, repository) = still_valid(db, job)?;
            return f(db, &p, &repository);
        }
        f(db, &p, &repository)
    })
}
/// The check after a namespaced job wrote memory vectors to the external
/// embedding cache. [`namespace_job_active`] before the write cannot see a
/// `namespace_delete` (or a `memory.delete` that removed the job) committing
/// between that check and the write, which would leave the erased memory's
/// vectors cached after the erase receipt said they were removed; so the job
/// is checked again after the write, and when it is no longer active the
/// namespace's whole key space is forgotten. The cache is only a cache:
/// forgetting entries other jobs of the namespace wrote costs a recompute.
pub(crate) fn forget_cached_if_erased(
    store: &Store,
    job: &Job,
    scope: &crate::memory_scope::MemoryScope,
    cache: &crate::embedding_cache::Cache,
) -> Result<()> {
    let Some(namespace) = scope.bind() else {
        return Ok(());
    };
    if !namespace_job_active(store, job, scope)? {
        cache.forget_in(&job.workspace, namespace)?;
    }
    Ok(())
}
/// Whether a namespaced job and its credential are still live (neither deleted
/// by `memory.delete`/`namespace_delete` nor revoked). Checked before writing
/// private memory vectors to the external embedding cache so an in-flight
/// `embed` job does not resurrect entries after erasure.
pub(crate) fn namespace_job_active(
    store: &Store,
    job: &Job,
    scope: &crate::memory_scope::MemoryScope,
) -> Result<bool> {
    let bind = scope.bind();
    store.read(|db| {
        let job_live: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM am_jobs WHERE id=? AND memory_namespace IS NOT DISTINCT FROM ?)",
            params![&job.id, bind],
            |r| r.get(0),
        )?;
        if !job_live {
            return Ok(false);
        }
        let cred_live: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM credentials WHERE workspace_id=? AND capability_hash=? AND revoked_at IS NULL AND memory_namespace IS NOT DISTINCT FROM ?)",
            params![&job.workspace, &job.principal_hash, bind],
            |r| r.get(0),
        )?;
        Ok(cred_live)
    })
}
/// `guarded` for steps that only read: the same lease, authority and source
/// checks on a read-only snapshot, so the step never holds the write lock.
pub fn guarded_read<T>(
    store: &Store,
    job: &Job,
    f: impl FnOnce(&Connection, &Principal, &Value) -> Result<T>,
) -> Result<T> {
    store.read(|db| {
        let (p, repository) = still_valid(db, job)?;
        f(db, &p, &repository)
    })
}
/// Lightweight cancellation/lease/revocation check for polling loops between
/// lease renewals: checks `am_jobs` and principal authorization without loading
/// or hashing source documents.
pub(crate) fn active_lightweight(store: &Store, job: &Job) -> Result<()> {
    store.read(|db| {
        let row = one(
            db,
            "SELECT state,lease_token,lease_until FROM am_jobs WHERE id=?",
            [&job.id],
        )?
        .ok_or_else(|| Error::conflict("Job was removed"))?;
        if row["state"] != "running"
            || s(&row, "lease_token") != job.lease
            || s(&row, "lease_until") < now().as_str()
        {
            return Err(Error::conflict("Job lease expired or was cancelled"));
        }
        authorize_hash(
            db,
            &job.workspace,
            &job.principal_hash,
            permission(&job.kind)?,
        )?;
        Ok(())
    })
}
/// The job still holds its lease, its principal still has the permission, and
/// the sources and reviewed memory it was queued against are unchanged.
fn still_valid(db: &Connection, job: &Job) -> Result<(Principal, Value)> {
    let row = one(
        db,
        "SELECT state,lease_token,lease_until FROM am_jobs WHERE id=?",
        [&job.id],
    )?
    .ok_or_else(|| Error::conflict("Job was removed"))?;
    if row["state"] != "running"
        || s(&row, "lease_token") != job.lease
        || s(&row, "lease_until") < now().as_str()
    {
        return Err(Error::conflict("Job lease expired or was cancelled"));
    }
    let p = authorize_hash(
        db,
        &job.workspace,
        &job.principal_hash,
        permission(&job.kind)?,
    )?;
    let repository = repo(db, &p, &job.repository)?;
    if !source_task(&job.kind) {
        // One listing of the sources serves both checks. A job runs them at
        // every step, so the text of the sources is not read again.
        let documents = memory::listing(db, &repository, &p)?;
        if memory::state(&documents) != s(&job.payload, "source_state") {
            return Err(Error::conflict(
                "Sources or source access changed during the job",
            ));
        }
        if job.payload["memory_state"].is_string()
            && memory::reviewed_state_scoped_of(db, &repository, &documents, p.memory_scope())?
                != s(&job.payload, "memory_state")
        {
            return Err(Error::conflict("Reviewed memory changed during the job"));
        }
    }
    Ok((p, repository))
}

/// The error of a job whose process stopped without finishing it.
pub(crate) const LEASE_EXPIRED: &str = "Worker lease expired; inference billing may be unknown";

/// Whether another run of the job could pay twice for one answer: a model
/// call of it is still open, or ended without a known bill for any other
/// reason than a short outage ([`model::transient`]).
fn unsettled_call(db: &Connection, job: &str) -> Result<bool> {
    Ok(rows(
        db,
        "SELECT state,error FROM am_call_reservations WHERE job_id=? AND state IN ('unknown_usage','started')",
        [job],
    )?
    .iter()
    .any(|call| {
        s(call, "state") == "started" || !call["error"].as_str().is_some_and(model::transient)
    }))
}

fn expire_leases(db: &Connection, stamp: &str) -> Result<()> {
    for job in rows(
        db,
        "SELECT id FROM am_jobs WHERE state='running' AND lease_until<? ORDER BY id",
        params![stamp],
    )? {
        let id = s(&job, "id");
        let again = if unsettled_call(db, id)? {
            "failed"
        } else {
            "retry"
        };
        db.execute("UPDATE am_jobs SET state=CASE WHEN attempt<max_attempts THEN ? ELSE 'failed' END,error=?,lease_token=NULL,lease_until=NULL,updated_at=? WHERE id=? AND state='running' AND lease_until<?",params![again,LEASE_EXPIRED,stamp,id,stamp])?;
    }
    Ok(())
}

/// Validate a workflow request before any database access; returns the
/// permission it needs. `config` is the workspace's effective configuration.
pub fn check(args: &Value, config: &model::Config) -> Result<&'static str> {
    let kind = string(args, "kind", 30)?;
    crate::archived::check(crate::archived::Surface::Workflow, args)?;
    if crate::ingestion::interactive(kind) {
        return Err(Error::bad(format!(
            "{kind} is an interactive operation; call it directly, it is never queued"
        )));
    }
    let permission = permission(kind)?;
    crate::workflow_retrieval::check(kind, args, config)?;
    if kind == crate::observer::KIND {
        crate::observer::validate_args(args)?;
    }
    if crate::prompt_rules::on(args)?
        && !["extract", "refresh", crate::observer::KIND].contains(&kind)
    {
        return Err(Error::bad(
            "prompt_rules applies only to extract, refresh and observer_notes",
        ));
    }
    if kind != crate::observer::KIND && args.get("parallel_sources").is_some() {
        return Err(Error::bad(
            "parallel_sources applies only to observer_notes",
        ));
    }
    if kind == "basic" {
        crate::query::Filter::parse(args)?;
        crate::untrusted::Cap::parse(args)?;
        if crate::composition::Parts::parse(args)?.is_some_and(|parts| parts.notes)
            && args[crate::composition::FIELD] != true
        {
            return Err(Error::bad(
                "compose.notes applies only to context; an answer reads notes with observer_notes",
            ));
        }
    } else if let Some(field) = [
        "where",
        "exclude",
        crate::composition::FIELD,
        crate::untrusted::FIELD,
    ]
    .into_iter()
    .find(|field| args.get(*field).is_some_and(|v| !v.is_null()))
    {
        // Refused rather than ignored: an answer over sources the caller
        // meant to leave out would look like a filtered one.
        return Err(Error::bad(format!(
            "{field} applies only to context and basic question answering"
        )));
    }
    // An answer job reads one project. Workspace scope is a
    // recall over several (`context`, MCP `recall_project`); an answer over
    // several projects would need their combined source state pinned, the
    // model's citations qualified by project, and grounding across them.
    if crate::workspace::Scope::parse(args)? == crate::workspace::Scope::Workspace
        || args.get("max_projects").is_some()
    {
        return Err(Error::bad(
            "scope workspace applies to context and recall_project; a workflow reads one project",
        ));
    }
    // Observer-note reading options apply to basic answers only; the notes
    // state is pinned here, never by the caller.
    if kind != "basic"
        && let Some(field) = ["observer_notes", "notes_tokens", "answer_contract"]
            .into_iter()
            .find(|f| args.get(*f).is_some())
    {
        return Err(Error::bad(format!(
            "{field} applies only to basic question answering"
        )));
    }
    if let Some(variants) = args.get("query_variants") {
        if !["basic", "recall"].contains(&kind) {
            return Err(Error::bad("query_variants apply only to basic and recall"));
        }
        graphicle_memory::retrieval::query_variants(variants).map_err(Error::from)?;
    }
    if args.get("note_keys").is_some() && !["basic", "recall"].contains(&kind) {
        return Err(Error::bad("note_keys applies only to basic and recall"));
    }
    let note_keys = crate::observer::KeyMode::parse(args.get("note_keys"))?.is_some();
    if args.get("auto").is_some() && kind != crate::observer::KIND {
        return Err(Error::bad("auto applies only to observer notes"));
    }
    if args.get("answer_contract").is_some_and(|v| {
        !v.as_str()
            .is_some_and(|c| crate::search::CONTRACTS.contains(&c))
    }) {
        return Err(Error::bad("Unknown answer_contract"));
    }
    if args.get("notes_state").is_some() {
        return Err(Error::bad("notes_state is pinned by the service"));
    }
    // grounded-v3 reads observer notes unless the caller turns them off,
    // and budgets them beside the evidence rather than inside it.
    let v3 = args["answer_contract"] == "grounded-v3";
    let reads_notes =
        args["observer_notes"] == true || (v3 && args.get("observer_notes").is_none());
    if args.get("notes_tokens").is_some() && !reads_notes {
        return Err(Error::bad("notes_tokens requires observer_notes"));
    }
    if kind == "basic" && note_keys && !reads_notes {
        return Err(Error::bad("note_keys requires observer_notes"));
    }
    integer(args, "notes_tokens", 0, if v3 { 64000 } else { 16000 })?;
    for field in [
        "memory_retrieval",
        "graph_retrieval",
        "doc_links",
        "symbol_links",
        "notes_first",
        "observer_notes",
        "verify_answer",
        "question_dates",
    ] {
        if args.get(field).is_some_and(|v| !v.is_boolean()) {
            return Err(Error::bad(format!("{field} must be true or false")));
        }
    }
    for (field, choices) in [
        ("dispatch", ["local", "redis"]),
        ("vector_backend", ["local", "qdrant"]),
    ] {
        if args
            .get(field)
            .is_some_and(|value| !value.as_str().is_some_and(|v| choices.contains(&v)))
        {
            return Err(Error::bad(format!("Unknown {field}")));
        }
    }

    let selected_model = args["model"]
        .as_str()
        .or_else(|| {
            (kind == "recall")
                .then(|| args["local_embedding_profile"].as_str())
                .flatten()
        })
        .or(if ["embed", "recall"].contains(&kind) {
            config.embedding_model.as_deref()
        } else {
            None
        });
    if !source_task(kind) {
        config.profile(selected_model)?;
    }
    Ok(permission)
}

/// Queue a checked workflow for `p` inside the caller's transaction.
pub fn queue(
    db: &Connection,
    p: &Principal,
    args: &Value,
    config: &model::Config,
) -> Result<Value> {
    let kind = string(args, "kind", 30)?;
    let bounds = crate::ingestion::Bounds::from_config(config);
    let note_keys = crate::observer::KeyMode::parse(args.get("note_keys"))?.is_some();
    let selected_model = args["model"]
        .as_str()
        .or_else(|| {
            (kind == "recall")
                .then(|| args["local_embedding_profile"].as_str())
                .flatten()
        })
        .or(if ["embed", "recall"].contains(&kind) {
            config.embedding_model.as_deref()
        } else {
            None
        });
    let repository = repo(db, p, string(args, "repository_id", 100)?)?;
    let identifier = s(&repository, "id");
    if let Some(reason) = unavailable(db, identifier, kind, args)? {
        return Err(Error::bad(reason));
    }
    if args.to_string().len() > 65536 {
        return Err(Error::bad("Workflow arguments exceed 64 KiB"));
    }
    let max_calls = integer(args, "max_calls", 4, 32)?.max(1);
    let max_input = integer(args, "max_input_tokens", 64000, 512000)?.max(512);
    let max_output = integer(args, "max_output_tokens", 8192, 64000)?.max(64);
    let max_attempts = integer(args, "max_attempts", 1, 3)?.max(1);
    let mut payload = args.clone();
    payload["max_calls"] = json!(max_calls);
    payload["max_input_tokens"] = json!(max_input);
    payload["max_output_tokens"] = json!(max_output);
    payload["runtime_revision"] = json!(runtime_revision());
    crate::workflow_retrieval::pin(&mut payload, config)?;
    let documents = memory::documents(db, &repository, p)?;
    payload["source_state"] = json!(memory::state(&documents));
    payload["memory_state"] = json!(memory::reviewed_state_scoped_of(
        db,
        &repository,
        &documents,
        p.memory_scope()
    )?);
    if !source_task(kind) {
        let (name, profile) = config.profile(selected_model)?;
        payload["model"] = json!(name);
        payload["model_key"] = json!(model::key(profile));
    }
    let v3 = kind == "basic" && args["answer_contract"] == "grounded-v3";
    if v3 && args.get("observer_notes").is_none() {
        payload["observer_notes"] = json!(true);
    }
    if (kind == "basic" && payload["observer_notes"] == true) || (kind == "recall" && note_keys) {
        payload["notes_state"] = json!(crate::observer::state(db, identifier, &documents)?);
    }
    if kind == "basic" {
        payload["answer_contract"] = json!(
            args["answer_contract"]
                .as_str()
                .unwrap_or(crate::search::DEFAULT_CONTRACT)
        );
    }
    // A source scan owns its cursor until completion or cancellation.
    // Idempotence alone is insufficient when two callers use different budgets.
    if source_task(kind) {
        let connector_id = string(args, "connector_id", 100)?;
        for mut active in rows(
            db,
            "SELECT id,state,payload FROM am_jobs WHERE repository_id=? AND kind=? AND state IN ('queued','retry','running')",
            params![identifier, kind],
        )? {
            decode(&mut active, "payload")?;
            if active["payload"]["connector_id"] == connector_id {
                return Ok(
                    json!({"id":active["id"],"state":active["state"],"kind":kind,"replayed":true}),
                );
            }
        }
    }
    if ["basic", "reflect"].contains(&kind)
        && args["semantic_retrieval"] != false
        && let Some(name) = args["embedding_model"]
            .as_str()
            .or(args["local_embedding_profile"].as_str())
            .or(config.embedding_model.as_deref())
    {
        let (_, profile) = config.profile(Some(name))?;
        payload["embedding_model"] = json!(name);
        payload["embedding_key"] = json!(model::key(profile));
    }
    let progress = match kind {
        "extract" => one(
            db,
            "SELECT count(*) AS count,max(created_at) AS latest FROM am_document_reads WHERE repository_id=? AND memory_namespace IS NOT DISTINCT FROM ?",
            params![identifier, p.memory_scope().bind()],
        )?,
        "embed" => one(
            db,
            "SELECT count(*) AS count FROM am_vectors WHERE repository_id=? AND (memory_namespace IS NOT DISTINCT FROM ? OR identity NOT LIKE 'memory:%')",
            params![identifier, p.memory_scope().bind()],
        )?,
        crate::observer::KIND => one(
            db,
            "SELECT count(*) AS count,max(created_at) AS latest FROM am_observer_notes WHERE repository_id=?",
            [identifier],
        )?,
        "connector" | "permissions" | "connector_probe" => one(
            db,
            "SELECT generation,cursor FROM am_connectors WHERE repository_id=? AND id=?",
            params![identifier, string(args, "connector_id", 100)?],
        )?,
        _ => None,
    };
    payload["progress"] = json!(progress);
    if kind == "connector_probe" && payload["retry_of"].is_null() {
        payload["requested_at"] = json!(now());
    }
    let input_hash = digest(&json!({"payload":payload,"principal":p.hash}));
    if let Some(mut old) = one(
        db,
        "SELECT id,state,result,error FROM am_jobs WHERE repository_id=? AND kind=? AND input_hash=? AND memory_namespace IS NOT DISTINCT FROM ?",
        params![identifier, kind, input_hash, p.memory_scope().bind()],
    )? {
        decode(&mut old, "result")?;
        old["replayed"] = json!(true);
        return Ok(old);
    }
    let active:i64=db.query_row("SELECT count(*) FROM am_jobs WHERE repository_id=? AND state IN ('queued','retry','running')",[identifier],|r|r.get(0))?;
    if active >= 100 {
        return Err(Error::bad("Project queue is full"));
    }
    let encoded = payload.to_string();
    crate::ingestion::check_queue_bytes(
        db,
        identifier,
        encoded.len(),
        bounds.max_queued_bytes_per_repository,
    )?;
    let identifier_job = id();
    let stamp = now();
    db.execute("INSERT INTO am_jobs(id,repository_id,kind,input_hash,payload,principal_hash,state,max_attempts,not_before,created_at,updated_at,memory_namespace) VALUES(?,?,?,?,?,?,'queued',?,?,?,?,?)",params![identifier_job,identifier,kind,input_hash,encoded,p.hash,max_attempts,stamp,stamp,stamp,p.memory_scope().bind()])?;
    store::event_scoped(
        db,
        identifier,
        p.memory_scope(),
        "workflow_queued",
        json!({"id":identifier_job,"kind":kind}),
    )?;
    Ok(
        json!({"id":identifier_job,"state":"queued","kind":kind,"limits":{"calls":max_calls,"input_tokens":max_input,"output_tokens":max_output},"replayed":false}),
    )
}

/// Which jobs [`Store::lease_job_filtered`] may take.
#[derive(Clone, Copy)]
enum Only<'a> {
    Any,
    /// The jobs of one kind of one project.
    Kind(&'a str, &'a str),
    /// The `link` jobs of a workspace.
    Links(&'a str),
}

impl Store {
    pub fn enqueue(
        &self,
        workspace: &str,
        token: &str,
        args: &Value,
        config: &model::Config,
    ) -> Result<Value> {
        // A sync queues these itself, with the labels of its commit.
        let kind = string(args, "kind", 30)?;
        if INTERNAL_KINDS.contains(&kind) {
            return Err(Error::bad(format!(
                "{kind} jobs are queued by a sync, never by a request"
            )));
        }
        self.enqueue_any(workspace, token, args, config)
    }
    /// [`Self::enqueue`] for a job of any kind: a retry repeats the stored
    /// payload of one that failed, whoever queued it.
    fn enqueue_any(
        &self,
        workspace: &str,
        token: &str,
        args: &Value,
        config: &model::Config,
    ) -> Result<Value> {
        let config = crate::settings::configuration(self, workspace, config)?;
        // Automatic observation rounds are marked by the service, never a caller.
        if args.get("auto").is_some() {
            return Err(Error::bad("auto is set by the service"));
        }
        let permission = check(args, &config)?;
        self.authorized(workspace, token, permission, |db, p| {
            queue(db, p, args, &config)
        })
        .inspect(|job| {
            if job["replayed"] == false {
                self.wake.notify_one();
            }
        })
    }
    pub fn job_status(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        self.authorized_read(workspace,token,"read",|db,p| {
            let repository=repo(db,p,string(args,"repository_id",100)?)?;
            let mut result=Vec::new();
            // The caller's source view and reviewed memory, read once per call.
            let mut documents:Option<Vec<Value>>=None;
            let mut sources:Option<String>=None;
            let mut reviewed:Option<String>=None;
            // The list is a recent window; an ID lookup must search outside it.
            let jobs = match args["job_id"].as_str() {
                Some(job_id) => rows(db,"SELECT id,kind,state,payload,principal_hash,attempt,result,error,created_at,updated_at FROM am_jobs WHERE repository_id=? AND id=? AND memory_namespace IS NOT DISTINCT FROM ?",params![s(&repository,"id"),job_id,p.memory_scope().bind()])?,
                None => rows(db,"SELECT id,kind,state,payload,principal_hash,attempt,result,error,created_at,updated_at FROM am_jobs WHERE repository_id=? AND memory_namespace IS NOT DISTINCT FROM ? ORDER BY created_at DESC LIMIT 100",params![s(&repository,"id"),p.memory_scope().bind()])?,
            };
            for mut row in jobs {
                if p.role!="owner" && s(&row,"principal_hash")!=p.hash {continue;}
                decode(&mut row,"result")?;decode(&mut row,"payload")?;
                // Work this program cannot run waits for one that can.
                if ["queued","retry"].contains(&s(&row,"state")) && let Some(reason)=unavailable(db,s(&repository,"id"),s(&row,"kind"),&row["payload"])? {row["waiting_for"]=json!(reason);}
                // An unsupported kind names its unit, whatever its state.
                if let Some(archived)=crate::archived::kind(s(&row,"kind")) {row["archived"]=json!(archived.listing());}
                // Job answers can include private evidence. Recheck the caller's
                // entire source view even after the job has finished.
                if !source_task(s(&row,"kind")) {
                    if documents.is_none() {documents=Some(memory::documents(db,&repository,p)?);}
                    let view=documents.as_deref().unwrap_or_default();
                    if sources.is_none() {sources=Some(memory::state(view));}
                    if Some(s(&row["payload"],"source_state"))!=sources.as_deref() {
                        row["result"]=Value::Null;row["result_unavailable"]=json!("source_view_changed");
                    }
                    if row["payload"]["memory_state"].is_string() {
                        if reviewed.is_none() {reviewed=Some(memory::reviewed_state_scoped_of(db,&repository,view,p.memory_scope())?);}
                        if Some(s(&row["payload"],"memory_state"))!=reviewed.as_deref() {
                            row["result"]=Value::Null;row["result_unavailable"]=json!("reviewed_memory_changed");
                        }
                    }
                }
                let mut calls=rows(db,"SELECT c.*,r.state AS call_state,r.usage_reported,r.error FROM am_model_calls c LEFT JOIN am_call_reservations r ON r.id=c.id WHERE c.job_id=? ORDER BY c.created_at",[s(&row,"id")])?;
                calls.iter_mut().for_each(crate::memory_scope::conceal);
                row["calls"]=json!(calls);row.as_object_mut().unwrap().remove("principal_hash");row.as_object_mut().unwrap().remove("payload");result.push(row);
            }
            if args["job_id"].is_string() {result.into_iter().next().ok_or_else(||Error::bad("Job unavailable"))}else{Ok(json!({"jobs":result}))}
        })
    }
    /// Explicitly retry a failed/cancelled job with a fresh bounded budget.
    /// The original attempt and its reported/unknown usage remain in history.
    pub fn retry_job(
        &self,
        workspace: &str,
        token: &str,
        args: &Value,
        config: &model::Config,
    ) -> Result<Value> {
        let retry = self.authorized(workspace, token, "read", |db, p| {
            let repository = repo(db, p, string(args, "repository_id", 100)?)?;
            // A job is retried only in the namespace that queued it; another
            // namespace's job is "unavailable", as an unknown id is, and the
            // owner does not re-run a namespace's job in shared memory.
            let mut old = one(
                db,
                "SELECT * FROM am_jobs WHERE repository_id=?1 AND id=?2 AND memory_namespace IS NOT DISTINCT FROM ?3",
                params![s(&repository, "id"), string(args, "job_id", 100)?, p.memory_scope().bind()],
            )?
            .ok_or_else(|| Error::bad("Job unavailable"))?;
            if p.role != "owner" && s(&old, "principal_hash") != p.hash {
                return Err(Error::denied());
            }
            if !crate::store::permitted(db, p, permission(s(&old, "kind"))?)? {
                return Err(Error::denied());
            }
            if !["failed", "cancelled"].contains(&s(&old, "state")) {
                return Err(Error::conflict(
                    "Only failed or cancelled work can be retried",
                ));
            }
            decode(&mut old, "payload")?;
            let mut payload = old["payload"].clone();
            payload["retry_of"] = old["id"].clone();
            payload["kind"] = old["kind"].clone();
            payload["repository_id"] = repository["id"].clone();
            // The child has its own idempotence key. Repeated clicks return it.
            for field in [
                "requested_at",
                "progress",
                "runtime_revision",
                "source_state",
                "memory_state",
                "model_key",
            ] {
                payload.as_object_mut().unwrap().remove(field);
            }
            Ok(payload)
        })?;
        let mut result = self.enqueue_any(workspace, token, &retry, config)?;
        result["retry_of"] = retry["retry_of"].clone();
        result["new_budget_authorized"] = json!(true);
        Ok(result)
    }
    pub fn cancel_job(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        self.authorized(workspace, token, "read", |db, p| {
            repo(db, p, string(args, "repository_id", 100)?)?;
            let job_id = string(args, "job_id", 100)?;
            let job = one(
                db,
                "SELECT * FROM am_jobs WHERE repository_id=?1 AND id=?2 AND (?3=1 OR memory_namespace IS NOT DISTINCT FROM ?4)",
                params![s(args, "repository_id"), job_id, i64::from(p.role == "owner"), p.memory_scope().bind()],
            )?
            .ok_or_else(|| Error::bad("Job unavailable"))?;
            if p.role != "owner" && s(&job, "principal_hash") != p.hash {
                return Err(Error::denied());
            }
            if ["queued", "retry", "running"].contains(&s(&job, "state")) {
                db.execute(
                    "UPDATE am_jobs SET state='cancelled',updated_at=?,lease_token=NULL WHERE id=?",
                    params![now(), job_id],
                )?;
            }
            Ok(json!({"id":job_id,"cancelled":true,"in_flight_provider_request_may_finish":true}))
        })
    }
    pub fn lease_job(&self) -> Result<Option<Job>> {
        self.lease_job_excluding(&[])
    }
    /// Kind of the job `lease_job` would offer next (priority order, honouring
    /// `not_before` and source/repository serialization), without leasing it.
    pub fn peek_ready_kind(&self) -> Result<Option<String>> {
        self.peek_ready_kind_excluding(&[])
    }
    /// [`Store::peek_ready_kind`] past the jobs whose kind is in `excluded`.
    pub fn peek_ready_kind_excluding(&self, excluded: &[&str]) -> Result<Option<String>> {
        let db = self.connect()?;
        let stamp = now();
        // A crashed worker may leave the only job running. Recover it before
        // admission checks, or an otherwise idle queue never retries it.
        // Ordinary idle polls remain reads and do not take the write lock.
        if one(
            &db,
            "SELECT 1 AS expired FROM am_jobs WHERE state='running' AND lease_until<? LIMIT 1",
            [&stamp],
        )?
        .is_some()
        {
            self.transaction(|db| expire_leases(db, &stamp))?;
        }
        Ok(one(
            &db,
            &READY_JOB_QUERY[usize::from(db.engine() == crate::db::Engine::Postgres)],
            params![stamp, json!(excluded).to_string()],
        )?
        .map(|row| s(&row, "kind").to_string()))
    }
    /// Lease the next ready job whose kind is not in `excluded` (G08 admission).
    /// Running work blocks other jobs in the same repository. Only explicitly
    /// opted-in observer jobs with disjoint source prefixes may overlap.
    pub fn lease_job_excluding(&self, excluded: &[&str]) -> Result<Option<Job>> {
        self.lease_job_filtered(excluded, Only::Any)
    }
    /// Lease the next ready job of exactly `kind` for one `repository`, leaving
    /// every other queued job untouched (`graphicle pr` runs its own
    /// projections synchronously in a store that may hold other work).
    pub fn lease_job_of_kind(&self, repository: &str, kind: &str) -> Result<Option<Job>> {
        self.lease_job_filtered(&[], Only::Kind(repository, kind))
    }
    /// Lease the next ready `link` job of `workspace`, whichever of its
    /// projects it belongs to.
    pub fn lease_link(&self, workspace: &str) -> Result<Option<Job>> {
        self.lease_job_filtered(&[], Only::Links(workspace))
    }
    fn lease_job_filtered(&self, excluded: &[&str], only: Only<'_>) -> Result<Option<Job>> {
        let (project, kind, workspace) = match only {
            Only::Any => (None, None, None),
            Only::Kind(project, kind) => (Some(project), Some(kind), None),
            Only::Links(workspace) => (None, None, Some(workspace)),
        };
        // Work only an extension runs stays queued while none is installed.
        let provider_sync = crate::connectors::provider_permission_sync();
        let mut excluded = excluded.to_vec();
        if !provider_sync {
            excluded.push(PERMISSIONS);
        }
        self.transaction(|db| {
            let stamp=now();
            expire_leases(db, &stamp)?;
            // Apply admission/repository filters before the candidate cap so
            // unrelated ready jobs cannot hide all eligible work.
            for mut row in rows(db,&LEASE_JOB_QUERY[usize::from(db.engine() == crate::db::Engine::Postgres)],params![stamp,json!(excluded).to_string(),project,kind,provider_sync,json!(known_kinds()).to_string(),workspace])? {
                // Known kinds only (?6); a kind unknown here stays queued.
                let Ok(permission)=permission(s(&row,"kind")) else {continue};
                if authorize_hash(db,s(&row,"workspace_id"),s(&row,"principal_hash"),permission).is_err() {
                    db.execute("UPDATE am_jobs SET state='cancelled',error='Credential unavailable',updated_at=? WHERE id=?",params![stamp,s(&row,"id")])?;continue;
                }
                decode(&mut row,"payload")?;let lease=id();
                let until=lease_end();
                db.execute("UPDATE am_jobs SET state='running',attempt=attempt+1,lease_token=?,lease_until=?,updated_at=? WHERE id=?",params![lease,until,stamp,s(&row,"id")])?;
                return Ok(Some(Job{id:s(&row,"id").into(),repository:s(&row,"repository_id").into(),workspace:s(&row,"workspace_id").into(),principal_hash:s(&row,"principal_hash").into(),lease,kind:s(&row,"kind").into(),payload:row["payload"].clone()}));
            }
            Ok(None)
        })
    }
    pub fn finish_job(&self, job: &Job, result: Result<Value>) -> Result<()> {
        self.transaction(|db| {
            let Some(current)=one(db,"SELECT * FROM am_jobs WHERE id=?",[&job.id])? else{return Ok(())};
            if s(&current,"lease_token")!=job.lease || current["state"]!="running" {return Ok(());}
            let (state,value,error)=match result {Ok(value)=>("complete",Some(value.to_string()),None),Err(error)=>{
                db.execute("DELETE FROM am_model_cache WHERE repository_id=? AND request_hash IN (SELECT request_hash FROM am_model_calls WHERE job_id=?)",params![job.repository,job.id])?;
                let retry=!unsettled_call(db,&job.id)? && current["attempt"].as_u64()<current["max_attempts"].as_u64() && error.status!=axum::http::StatusCode::CONFLICT && error.status!=axum::http::StatusCode::FORBIDDEN;
                (if retry {"retry"}else{"failed"},None,Some(error.message))
            }};
            // Exponential backoff per attempt (G08): 30 s, 60 s, 120 s, ... capped.
            let later=crate::ingestion::backoff_stamp(current["attempt"].as_u64().unwrap_or(1));
            db.execute("UPDATE am_jobs SET state=?,result=?,error=?,not_before=?,lease_token=NULL,lease_until=NULL,updated_at=? WHERE id=?",params![state,value,error,later,now(),job.id])?;
            store::job_event(db,&job.repository,&job.id,"workflow_finished",json!({"id":job.id,"state":state}))?;Ok(())
        })
    }
}
pub fn renew(db: &Connection, job: &Job) -> Result<()> {
    db.execute("UPDATE am_jobs SET lease_until=?,updated_at=? WHERE id=? AND lease_token=? AND state='running'",params![lease_end(),now(),job.id,job.lease])?;
    Ok(())
}
#[derive(Clone)]
pub struct Worker {
    pub store: Store,
    pub config: Arc<model::Config>,
    pub client: reqwest::Client,
    pub(crate) redis:
        Arc<std::sync::Mutex<std::collections::HashMap<String, redis::aio::MultiplexedConnection>>>,
}
impl Worker {
    pub fn new(store: Store, config: model::Config) -> Result<Self> {
        let config = config.owned();
        config.validate()?;
        Ok(Self {
            store,
            config: Arc::new(config),
            client: model::client()?,
            redis: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        })
    }
    pub async fn once(&self) -> Result<bool> {
        self.once_except(&[]).await
    }
    pub async fn once_job(&self) -> Result<bool> {
        Ok(self.turn_with(&[], false).await?.0)
    }
    /// [`Worker::once`] that leaves the jobs whose kind is in `left` to
    /// another process ([`crate::serve_jobs`]).
    pub async fn once_except(&self, left: &[&'static str]) -> Result<bool> {
        Ok(self.turn_with(left, true).await?.0)
    }
    /// [`Worker::once`] for a process that may end after it: also the
    /// workspace of the job it ran, when that was a `link` job. Such a process
    /// calls [`Worker::link_what_waits`] before it ends.
    pub async fn once_linking(&self) -> Result<(bool, Option<String>)> {
        let (worked, job) = self.turn_with(&[], true).await?;
        Ok((
            worked,
            job.filter(|job| job.kind == "link")
                .map(|job| job.workspace),
        ))
    }
    /// [`run_waiting_links`] off the async executor.
    pub async fn link_what_waits(&self, workspace: String) -> Result<()> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || run_waiting_links(&store, &workspace))
            .await
            .map_err(|_| Error::bad("Cross-repository linking interrupted"))??;
        Ok(())
    }
    /// Run the next job, if any: whether anything was done, and that job.
    async fn turn_with(
        &self,
        left: &[&'static str],
        run_maintenance: bool,
    ) -> Result<(bool, Option<Job>)> {
        let cleaned = if run_maintenance {
            crate::projection::once(&self.store, &self.client).await?
        } else {
            false
        };
        // G08 admission: lease only work whose CPU/model permit is in hand, so
        // a job never spends its lease waiting behind another worker.
        let bounds = crate::ingestion::Bounds::from_config(&self.config);
        let limiter = crate::ingestion::Limiter::global(&bounds);
        let (mut admission, mut excluded) = limiter.try_admit();
        let Some(next) = self.store.peek_ready_kind_excluding(left)? else {
            return Ok((cleaned, None));
        };
        // Priority order is preserved: when the head job needs a permit another
        // worker holds, wait for admission rather than skipping past it.
        let leased = if excluded.contains(&next.as_str()) {
            drop(admission);
            admission = limiter.admit().await;
            self.store.lease_job_excluding(left)?
        } else {
            excluded.extend(left);
            self.store.lease_job_excluding(&excluded)?
        };
        let Some(job) = leased else {
            return Ok((cleaned, None));
        };
        admission.retain_for(&job.kind);
        let result = crate::workflows::execute(self, &job).await;
        drop(admission);
        self.store.finish_job(&job, result)?;
        // A finished automatic round or source sync may call for the next
        // observation round now rather than at the next scheduler poll.
        let connector = job.payload["auto"]["connector_id"]
            .as_str()
            .or(job.payload["connector_id"]
                .as_str()
                .filter(|_| job.kind == "connector"))
            .map(str::to_string);
        if let Some(connector) = connector {
            let store = self.store.clone();
            let config = self.config.clone();
            let _ = tokio::task::spawn_blocking(move || {
                store.auto_observe(&config, Some(connector.as_str())).ok();
            })
            .await;
        }
        Ok((true, Some(job)))
    }
    /// Whether `infer` would accept one more uncached call of this size, so a
    /// batch workflow can stop cleanly instead of failing on its budget.
    pub fn fits(&self, job: &Job, input_tokens: usize) -> Result<bool> {
        guarded_read(&self.store, job, |db, _, _| {
            let totals=one(db,"SELECT count(*) AS calls,coalesce(sum(input_reserved),0) AS input,coalesce(sum(output_reserved),0) AS output FROM am_call_reservations WHERE job_id=?",[&job.id])?.unwrap();
            let used = |key: &str| totals[key].as_u64().unwrap_or(0);
            Ok(
                used("calls") < job.payload["max_calls"].as_u64().unwrap_or(4)
                    && used("input") + input_tokens as u64
                        <= job.payload["max_input_tokens"].as_u64().unwrap_or(64000)
                    && job.payload["max_output_tokens"]
                        .as_u64()
                        .unwrap_or(8192)
                        .saturating_sub(used("output"))
                        >= 64,
            )
        })
    }
    /// `input` as a model may read it: without credentials, and without the
    /// pieces of credentials that the edges of its excerpts cut off from the
    /// sources it names.
    fn outgoing(&self, job: &Job, input: &Value) -> Result<Value> {
        let mut names = BTreeSet::new();
        source_names(input, &mut names);
        let mut secrets = crate::outgoing::Secrets::default();
        if !names.is_empty() {
            guarded_read(&self.store, job, |db, p, repository| {
                for name in &names {
                    if let Some(source) = memory::document(db, repository, p, name)? {
                        secrets.read(s(&source, "content"));
                    }
                }
                Ok(())
            })?;
        }
        let mut input = input.clone();
        secrets.mask_value(&mut input);
        Ok(crate::outgoing::value(&input))
    }
    pub async fn infer(
        &self,
        job: &Job,
        instructions: &str,
        input: &Value,
        schema: &Value,
    ) -> Result<Value> {
        Ok(self
            .infer_capped(job, instructions, input, schema, &[])
            .await?
            .0)
    }
    /// [`Worker::infer`] for a reply whose top-level arrays named in `capped`
    /// may hold more items than the schema's `maxItems` allows: each such
    /// array keeps its first items up to that cap ([`cap_arrays`]) before the
    /// reply is checked against the schema, so the cap still holds. The
    /// reply, and for each array cut how many items the model returned and
    /// how many were kept, for the job's record.
    pub async fn infer_capped(
        &self,
        job: &Job,
        instructions: &str,
        input: &Value,
        schema: &Value,
        capped: &[&str],
    ) -> Result<(Value, Value)> {
        // Cleaned here as well as on the way out: the reply is cached under the
        // request that is sent (one without credentials keeps its key), and
        // only here is it known which sources the excerpts were cut from.
        let input = &self.outgoing(job, input)?;
        let config = crate::settings::configuration(&self.store, &job.workspace, &self.config)?;
        let (_, profile) = config.profile(job.payload["model"].as_str())?;
        if s(&job.payload, "model_key") != model::key(profile) {
            return Err(Error::conflict("Model configuration changed after queuing"));
        }
        let credential =
            crate::settings::credential(&self.store, &job.workspace, &self.config, profile)?;
        let namespace = guarded_read(&self.store, job, |_, p, _| {
            Ok(p.memory_scope().bind().map(str::to_owned))
        })?;
        let mut request = json!({"model":model::key(profile),"instructions":instructions,"input":input,"schema":schema,"scope":job.repository,"source_state":job.payload["source_state"]});
        if let Some(ref namespace) = namespace {
            request["memory_namespace"] = json!(namespace);
        }
        let request_hash = digest(&request);
        let reservation = id();
        let input_tokens = model::request_tokens(instructions, input, schema);
        let mut output_limit = profile.output_limit;
        let cached = guarded(&self.store, job, |db, _, _| {
            renew(db, job)?;
            if let Some(row) = one(
                db,
                "SELECT result FROM am_model_cache WHERE repository_id=? AND request_hash=? AND source_state=? AND memory_namespace IS NOT DISTINCT FROM ?",
                params![
                    job.repository,
                    request_hash,
                    s(&job.payload, "source_state"),
                    namespace.as_deref()
                ],
            )? {
                db.execute(
                    "INSERT INTO am_model_calls(id,repository_id,job_id,provider,model,request_hash,input_tokens,output_tokens,elapsed_ms,cached,created_at,memory_namespace) VALUES(?,?,?,?,?,?,?,?,?,?,?,(SELECT memory_namespace FROM am_jobs WHERE id=?3))",
                    params![
                        reservation,
                        job.repository,
                        job.id,
                        profile.protocol,
                        profile.model,
                        request_hash,
                        0,
                        0,
                        0,
                        1,
                        now()
                    ],
                )?;
                return Ok(Some(
                    serde_json::from_str::<model::Reply>(s(&row, "result"))
                        .map_err(|_| Error::bad("Invalid model cache"))?,
                ));
            }
            let totals=one(db,"SELECT count(*) AS calls,coalesce(sum(input_reserved),0) AS input,coalesce(sum(output_reserved),0) AS output FROM am_call_reservations WHERE job_id=?",[&job.id])?.unwrap();
            let remaining = (job.payload["max_output_tokens"].as_u64().unwrap_or(8192) as usize)
                .saturating_sub(totals["output"].as_u64().unwrap_or(0) as usize);
            output_limit = output_limit.min(remaining);
            if totals["calls"].as_u64().unwrap_or(0)
                >= job.payload["max_calls"].as_u64().unwrap_or(4)
                || totals["input"].as_u64().unwrap_or(0) + input_tokens as u64
                    > job.payload["max_input_tokens"].as_u64().unwrap_or(64000)
                || output_limit < 64
            {
                return Err(Error::bad(
                    "Workflow inference budget exhausted; completed work is retained",
                ));
            }
            db.execute("INSERT INTO am_call_reservations(id,job_id,request_hash,state,input_reserved,output_reserved,created_at,memory_namespace) VALUES(?,?,?,'started',?,?,?,(SELECT memory_namespace FROM am_jobs WHERE id=?2))",params![reservation,job.id,request_hash,input_tokens,output_limit,now()])?;
            db.execute(
                "INSERT INTO am_model_calls(id,repository_id,job_id,provider,model,request_hash,input_tokens,output_tokens,elapsed_ms,cached,created_at,memory_namespace) VALUES(?,?,?,?,?,?,?,?,?,?,?,(SELECT memory_namespace FROM am_jobs WHERE id=?3))",
                params![
                    reservation,
                    job.repository,
                    job.id,
                    profile.protocol,
                    profile.model,
                    request_hash,
                    input_tokens,
                    output_limit,
                    0,
                    0,
                    now()
                ],
            )?;
            Ok(None)
        })?;
        if let Some(reply) = cached {
            let mut value = reply.json_for(schema)?;
            let cut = cap_arrays(schema, &mut value, capped);
            validate_output(schema, &value)?;
            return Ok((value, cut));
        }
        let reply = if job.payload["dispatch"] == "redis" {
            crate::distributed::generate(
                self,
                job,
                profile,
                instructions,
                input,
                schema,
                output_limit,
            )
            .await
        } else {
            model::generate_with_credential(
                &self.client,
                profile,
                instructions,
                input,
                schema,
                output_limit,
                credential.as_deref(),
            )
            .await
        };
        // Record even a failed/unknown provider call independently of job access.
        self.store.transaction(|db| {
            match &reply {
                Ok(reply)=>{
                    db.execute("UPDATE am_call_reservations SET state='finished',input_reserved=?,output_reserved=?,usage_reported=?,finished_at=? WHERE id=?",params![reply.input_tokens,reply.output_tokens,reply.usage_reported,now(),reservation])?;
                    db.execute("UPDATE am_model_calls SET input_tokens=?,output_tokens=?,elapsed_ms=?,model=? WHERE id=?",params![reply.input_tokens,reply.output_tokens,reply.elapsed_ms,reply.model,reservation])?;
                },Err(error)=>{
                    let reported = error.provider_failure.as_ref().and_then(|failure|
                        failure.input_tokens.zip(failure.output_tokens));
                    if let Some((input, output)) = reported {
                        db.execute("UPDATE am_call_reservations SET state='failed',input_reserved=?,output_reserved=?,usage_reported=1,error=?,finished_at=? WHERE id=?",params![input,output,error.message,now(),reservation])?;
                        db.execute("UPDATE am_model_calls SET input_tokens=?,output_tokens=? WHERE id=?",params![input,output,reservation])?;
                    } else {
                        db.execute("UPDATE am_call_reservations SET state='unknown_usage',error=?,finished_at=? WHERE id=?",params![error.message,now(),reservation])?;
                    }
                    if let Some(failure) = &error.provider_failure {
                        db.execute("UPDATE am_model_calls SET elapsed_ms=?,model=? WHERE id=?",params![failure.elapsed_ms,failure.model,reservation])?;
                    }
                }
            }Ok(())
        })?;
        let reply = reply?;
        let raw = reply.json()?;
        let mut value = reply.json_for(schema)?;
        let restored = value != raw;
        let cut = cap_arrays(schema, &mut value, capped);
        validate_output(schema, &value)?;
        guarded(&self.store, job, |db, p, _| {
            if restored {
                store::event_scoped(
                    db,
                    &job.repository,
                    p.memory_scope(),
                    "model_array_envelope_restored",
                    json!({"job_id":job.id,"request_hash":request_hash,"semantic_fields_changed":false}),
                )?;
            }
            db.execute(
                "INSERT INTO am_model_cache(repository_id,request_hash,source_state,result,created_at,memory_namespace) VALUES(?,?,?,?,?,?) ON CONFLICT(repository_id,request_hash) DO UPDATE SET source_state=excluded.source_state,result=excluded.result,created_at=excluded.created_at WHERE am_model_cache.memory_namespace IS NOT DISTINCT FROM excluded.memory_namespace",
                params![
                    job.repository,
                    request_hash,
                    s(&job.payload, "source_state"),
                    serde_json::to_string(&reply)?,
                    now(),namespace.as_deref()
                ],
            )?;
            db.execute("DELETE FROM am_model_cache WHERE repository_id=? AND memory_namespace IS NOT DISTINCT FROM ? AND request_hash IN (SELECT request_hash FROM am_model_cache WHERE repository_id=? AND memory_namespace IS NOT DISTINCT FROM ? ORDER BY created_at DESC LIMIT ALL OFFSET 500)",params![job.repository,namespace.as_deref(),job.repository,namespace.as_deref()])?;
            // A cached answer is only as current as the principal that produced it.
            crate::invalidation::record_dependency(
                db,
                &job.workspace,
                (
                    crate::invalidation::ANSWER,
                    &format!("{}:{}", job.repository, request_hash),
                ),
                (crate::invalidation::PRINCIPAL, &job.principal_hash),
            )?;
            Ok(())
        })?;
        Ok((value, cut))
    }
    pub async fn embeddings(
        &self,
        job: &Job,
        profile: &model::Profile,
        texts: &[String],
    ) -> Result<Vec<Vec<f64>>> {
        self.embeddings_for(job, profile, texts, false).await
    }
    /// Embed retrieval questions; local models apply their manifest query prefix.
    pub async fn query_embeddings(
        &self,
        job: &Job,
        profile: &model::Profile,
        texts: &[String],
    ) -> Result<Vec<Vec<f64>>> {
        self.embeddings_for(job, profile, texts, true).await
    }
    async fn embeddings_for(
        &self,
        job: &Job,
        profile: &model::Profile,
        texts: &[String],
        query: bool,
    ) -> Result<Vec<Vec<f64>>> {
        let input = texts
            .iter()
            .map(|t| graphicle_memory::text::count(t))
            .sum::<usize>();
        let credential =
            crate::settings::credential(&self.store, &job.workspace, &self.config, profile)?;
        let call_id = id();
        let mut request = json!({"model":model::key(profile),"input":texts,"scope":job.repository});
        if query {
            request["role"] = json!("query");
        }
        let request_hash = digest(&request);
        guarded(&self.store, job, |db, _, _| {
            renew(db, job)?;
            let totals=one(db,"SELECT count(*) AS calls,coalesce(sum(input_reserved),0) AS input FROM am_call_reservations WHERE job_id=?",[&job.id])?.unwrap();
            if totals["calls"].as_u64().unwrap_or(0)
                >= job.payload["max_calls"].as_u64().unwrap_or(4)
                || totals["input"].as_u64().unwrap_or(0) + input as u64
                    > job.payload["max_input_tokens"].as_u64().unwrap_or(64000)
            {
                return Err(Error::bad("Embedding budget exhausted"));
            }
            db.execute("INSERT INTO am_call_reservations(id,job_id,request_hash,state,input_reserved,output_reserved,created_at,memory_namespace) VALUES(?,?,?,'started',?,0,?,(SELECT memory_namespace FROM am_jobs WHERE id=?2))",params![call_id,job.id,request_hash,input,now()])?;
            db.execute(
                "INSERT INTO am_model_calls(id,repository_id,job_id,provider,model,request_hash,input_tokens,output_tokens,elapsed_ms,cached,created_at,memory_namespace) VALUES(?,?,?,?,?,?,?,?,?,?,?,(SELECT memory_namespace FROM am_jobs WHERE id=?3))",
                params![
                    call_id,
                    job.repository,
                    job.id,
                    profile.protocol,
                    profile.model,
                    request_hash,
                    input,
                    0,
                    0,
                    0,
                    now()
                ],
            )?;
            Ok(())
        })?;
        let start = std::time::Instant::now();
        let result =
            model::embed_role(&self.client, profile, texts, credential.as_deref(), query).await;
        self.store.transaction(|db| {
            match &result {Ok((_,tokens,reported))=>{
                db.execute("UPDATE am_call_reservations SET state='finished',input_reserved=?,usage_reported=?,finished_at=? WHERE id=?",params![tokens,reported,now(),call_id])?;
                db.execute("UPDATE am_model_calls SET input_tokens=?,elapsed_ms=? WHERE id=?",params![tokens,start.elapsed().as_millis() as u64,call_id])?;
            },Err(error)=>{db.execute("UPDATE am_call_reservations SET state='unknown_usage',error=?,finished_at=? WHERE id=?",params![error.message,now(),call_id])?;}}Ok(())
        })?;
        let (vectors, _, _) = result?;
        guarded_read(&self.store, job, |_, _, _| Ok(()))?;
        Ok(vectors)
    }
}
/// The ids of sources that `input` names: strings that are one, a passage's
/// (`<source>:<offset>`) without its offset.
fn source_names(input: &Value, out: &mut BTreeSet<String>) {
    match input {
        Value::String(name)
            if name.len() <= 1500
                && (name.starts_with("file:") || name.starts_with("connector:")) =>
        {
            if let Some((source, offset)) = name.rsplit_once(':')
                && !offset.is_empty()
                && offset.bytes().all(|b| b.is_ascii_digit())
            {
                out.insert(source.to_string());
            }
            out.insert(name.clone());
        }
        Value::Array(items) => items.iter().for_each(|item| source_names(item, out)),
        Value::Object(fields) => fields.values().for_each(|held| source_names(held, out)),
        _ => {}
    }
}
/// How a reply that fails its output schema is reported (see `validate_output`).
pub const CONTRACT_MISMATCH: &str = "Model output does not match the workflow contract";
/// Cut each top-level array of `value` that `capped` names to the
/// `maxItems` that `schema` gives it, keeping its first items. A model that
/// is not held to the schema (a tool's input schema is a hint to Claude, for
/// example) can cite more passages than the answer contract keeps. For each
/// array cut: `{"returned": items in the reply, "kept": the cap}`.
pub fn cap_arrays(schema: &Value, value: &mut Value, capped: &[&str]) -> Value {
    let mut cut = serde_json::Map::new();
    for &field in capped {
        let Some(cap) = schema["properties"][field]["maxItems"].as_u64() else {
            continue;
        };
        let cap = usize::try_from(cap).unwrap_or(usize::MAX);
        if let Some(items) = value.get_mut(field).and_then(Value::as_array_mut)
            && items.len() > cap
        {
            cut.insert(field.into(), json!({"returned":items.len(),"kept":cap}));
            items.truncate(cap);
        }
    }
    Value::Object(cut)
}
fn validate_output(schema: &Value, value: &Value) -> Result<()> {
    let validator = jsonschema::validator_for(&model::strict_schema(schema))
        .map_err(|_| Error::bad("Invalid workflow output schema"))?;
    if let Some(error) = validator.iter_errors(value).next() {
        return Err(Error::bad(format!(
            "{CONTRACT_MISMATCH} at {} (schema {}); no memory was committed",
            error.instance_path, error.schema_path
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sync behind a `link` job leaves its own to that process when it
    /// renews its lease, and ends the lease of one that gives no sign of life.
    #[test]
    fn a_link_job_whose_process_is_silent_is_taken_over() {
        use std::time::{Duration, Instant};
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let ws = store.create_workspace("Links").unwrap();
        let workspace = s(&ws, "id").to_string();
        let owner = s(&ws, "capability").to_string();
        let [first, second] = ["first", "second"].map(|key| {
            let project = store
                .register(&workspace, &owner, &json!({"project_key":key,"name":key}))
                .unwrap();
            store
                .authorized(&workspace, &owner, "read", |db, p| {
                    enqueue_link(db, s(&project, "id"), p, key)
                })
                .unwrap();
            // The first runs; the second then waits behind it.
            let leased = store.lease_link(&workspace).unwrap();
            assert_eq!(leased.is_some(), key == "first");
            (s(&project, "id").to_string(), leased)
        });
        let running = first.1.unwrap();
        let look = |silence| behind_a_link(&store, &second.0, &|| false, false, silence).unwrap();

        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(600));
                store.transaction(|db| renew(db, &running)).unwrap();
            });
            assert!(!look(Duration::from_secs(60)), "its process lives");
        });
        let began = Instant::now();
        assert!(look(Duration::from_secs(1)), "nothing from it for a second");
        assert!(began.elapsed() >= Duration::from_secs(1));
        let taken = store.lease_job_of_kind(&second.0, "link").unwrap();
        assert!(taken.is_some(), "its lease has ended");
        let error = store.transaction(|db| leased(db, &running)).unwrap_err();
        assert!(error.message.contains("lease expired"), "{}", error.message);
    }

    #[test]
    fn namespace_job_active_detects_deleted_job_and_revoked_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let ws = store.create_workspace("Jobs").unwrap();
        let workspace = s(&ws, "id").to_string();
        let owner = s(&ws, "capability").to_string();
        let repo = s(
            &store
                .register(&workspace, &owner, &json!({"project_key":"j","name":"j"}))
                .unwrap(),
            "id",
        )
        .to_string();
        let granted = store
            .grant(
                &workspace,
                &owner,
                &json!({"role":"agent","label":"a","memory_namespace":"dev-a","self_review":true}),
            )
            .unwrap();
        let token = s(&granted, "capability").to_string();
        let cred_id = s(&granted, "id").to_string();
        let hash = graphicle_memory::text::sha256(token.as_bytes());
        let scope = store
            .authorized_read(&workspace, &token, "read", |_, p| {
                Ok(p.memory_scope().clone())
            })
            .unwrap();
        let db = store.connect().unwrap();
        db.execute(
            "INSERT INTO am_jobs(id,repository_id,kind,input_hash,state,payload,principal_hash,attempt,max_attempts,not_before,created_at,updated_at,memory_namespace) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                "job-live",
                &repo,
                "embed",
                "ih-live",
                "running",
                "{}",
                &hash,
                1,
                1,
                "2026-01-01T00:00:00Z",
                "2026-01-01T00:00:00Z",
                "2026-01-01T00:00:00Z",
                "dev-a"
            ],
        )
        .unwrap();
        let job = Job {
            id: "job-live".into(),
            repository: repo,
            workspace,
            principal_hash: hash,
            lease: "lease".into(),
            kind: "embed".into(),
            payload: json!({}),
        };
        assert!(namespace_job_active(&store, &job, &scope).unwrap());
        db.execute(
            "UPDATE credentials SET revoked_at='2026-01-02T00:00:00Z' WHERE id=? AND memory_namespace='dev-a'",
            [&cred_id],
        )
        .unwrap();
        assert!(!namespace_job_active(&store, &job, &scope).unwrap());
        db.execute(
            "UPDATE credentials SET revoked_at=NULL WHERE id=? AND memory_namespace='dev-a'",
            [&cred_id],
        )
        .unwrap();
        assert!(namespace_job_active(&store, &job, &scope).unwrap());
        db.execute(
            "DELETE FROM am_jobs WHERE id='job-live' AND memory_namespace='dev-a'",
            [],
        )
        .unwrap();
        assert!(!namespace_job_active(&store, &job, &scope).unwrap());
    }

    /// A `namespace_delete` that commits between the check before an `embed`
    /// job's cache write and the write itself: the check after the write
    /// finds the job gone and forgets the namespace's cached vectors, while
    /// a live job's entries and other namespaces' entries stay.
    #[test]
    fn an_erase_during_a_cache_write_leaves_no_cached_vectors() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let ws = store.create_workspace("Cache").unwrap();
        let workspace = s(&ws, "id").to_string();
        let owner = s(&ws, "capability").to_string();
        let repo = s(
            &store
                .register(&workspace, &owner, &json!({"project_key":"c","name":"c"}))
                .unwrap(),
            "id",
        )
        .to_string();
        let key = |label: &str, namespace: &str| {
            let granted = store
                .grant(
                    &workspace,
                    &owner,
                    &json!({"role":"agent","label":label,"memory_namespace":namespace,"self_review":true}),
                )
                .unwrap();
            let token = s(&granted, "capability").to_string();
            let scope = store
                .authorized_read(&workspace, &token, "read", |_, p| {
                    Ok(p.memory_scope().clone())
                })
                .unwrap();
            (graphicle_memory::text::sha256(token.as_bytes()), scope)
        };
        let (hash, scope) = key("a", "dev-a");
        let (_, other) = key("b", "dev-b");
        let db = store.connect().unwrap();
        db.execute(
            "INSERT INTO am_jobs(id,repository_id,kind,input_hash,state,payload,principal_hash,attempt,max_attempts,not_before,created_at,updated_at,memory_namespace) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                "job-embed",
                &repo,
                "embed",
                "ih-embed",
                "running",
                "{}",
                &hash,
                1,
                1,
                "2026-01-01T00:00:00Z",
                "2026-01-01T00:00:00Z",
                "2026-01-01T00:00:00Z",
                "dev-a"
            ],
        )
        .unwrap();
        let job = Job {
            id: "job-embed".into(),
            repository: repo,
            workspace: workspace.clone(),
            principal_hash: hash,
            lease: "lease".into(),
            kind: "embed".into(),
            payload: json!({}),
        };
        let cache = crate::embedding_cache::Cache::open(&dir.path().join("cache.sqlite"), "m")
            .unwrap()
            .for_workspace(&workspace);
        let vector = [0.5, -1.0];
        cache
            .put_in(Some(&scope), [("private\ntext", vector.as_slice())])
            .unwrap();
        cache
            .put_in(Some(&other), [("other\ntext", vector.as_slice())])
            .unwrap();
        // A live job keeps what it wrote.
        forget_cached_if_erased(&store, &job, &scope, &cache).unwrap();
        assert!(
            cache
                .get_in(Some(&scope), "private\ntext")
                .unwrap()
                .is_some()
        );
        // The erase removes the job (and revokes its key) after the write.
        db.execute(
            "DELETE FROM am_jobs WHERE id='job-embed' AND memory_namespace='dev-a'",
            [],
        )
        .unwrap();
        forget_cached_if_erased(&store, &job, &scope, &cache).unwrap();
        assert_eq!(cache.get_in(Some(&scope), "private\ntext").unwrap(), None);
        assert!(cache.get_in(Some(&other), "other\ntext").unwrap().is_some());
    }
}
