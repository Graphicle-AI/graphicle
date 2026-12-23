//! Which background jobs `graphicle serve` runs itself.
//!
//! By default the server's worker runs every job, which is right for one
//! machine. Building code graphs and linking them needs far more memory than
//! answering requests, so a server of many projects can leave that work
//! (`--jobs no-graph`), or every job (`--jobs none`), to `graphicle worker`
//! or to the process that syncs. A job no process takes would wait without a
//! word, so the server then says what waits: on standard error ([`watch`])
//! and in the job's status ([`ServeJobs::explain`]).
use crate::db::{Connection, params};
use crate::store::{Store, rows, s};
use crate::{Error, Result, jobs, now};
use clap::ValueEnum;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

/// The setting `--jobs` overrides.
pub const ENV: &str = "GRAPHICLE_SERVE_JOBS";
/// The jobs that read or build whole code graphs.
pub const GRAPH_JOBS: &[&str] = &["project", "link"];
/// How long a job may wait, ready and with no process on such work, before
/// the server says so.
pub const NOTICE_AFTER: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(15);

/// The jobs a server's own worker runs (`graphicle serve --jobs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum ServeJobs {
    /// Every job.
    #[default]
    All,
    /// Every job but `project` and `link`, which build and link code graphs.
    NoGraph,
    /// No job: the server runs no worker.
    None,
}

impl ServeJobs {
    /// `flag`, else the environment's choice ([`ENV`]), else every job.
    pub fn chosen(flag: Option<Self>) -> Result<Self> {
        match (flag, std::env::var_os(ENV)) {
            (Some(flag), _) => Ok(flag),
            (None, Some(value)) => Self::parse(&value.to_string_lossy()),
            (None, None) => Ok(Self::All),
        }
    }

    fn parse(value: &str) -> Result<Self> {
        let value = value.trim();
        if value.is_empty() {
            return Ok(Self::All);
        }
        <Self as ValueEnum>::from_str(value, false)
            .map_err(|_| Error::bad(format!("{ENV} is {value:?}; use all, no-graph or none")))
    }

    fn name(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::NoGraph => "no-graph",
            Self::None => "none",
        }
    }

    /// The kinds this server's worker leaves queued.
    pub fn left(self) -> &'static [&'static str] {
        match self {
            Self::NoGraph => GRAPH_JOBS,
            Self::All | Self::None => &[],
        }
    }

    /// Whether this server leaves jobs of `kind` to another process.
    pub fn leaves(self, kind: &str) -> bool {
        self == Self::None || self.left().contains(&kind)
    }

    /// What runs the jobs this server leaves.
    fn runner(self) -> &'static str {
        match self {
            Self::NoGraph => "`graphicle worker` or `graphicle sync`",
            Self::All | Self::None => "`graphicle worker`",
        }
    }

    /// The line a server that leaves jobs starts with.
    pub fn starting(self) -> Option<String> {
        let what = match self {
            Self::All => return None,
            Self::NoGraph => "no project or link jobs",
            Self::None => "no background jobs",
        };
        Some(format!(
            "graphicle: this server runs {what} (--jobs {}); {} on this data folder runs them",
            self.name(),
            self.runner()
        ))
    }

    /// Add to a job status (`workflow.status`: one job, or a list under
    /// `jobs`) what a queued job this server leaves waits for.
    pub fn explain(self, mut status: Value) -> Value {
        if self == Self::All {
            return status;
        }
        let mark = |job: &mut Value| {
            let waits = matches!(job["state"].as_str(), Some("queued" | "retry"));
            if waits && job["waiting_for"].is_null() && self.leaves(s(job, "kind")) {
                job["waiting_for"] = json!(format!(
                    "{}: this server leaves these jobs to another process (--jobs {})",
                    self.runner(),
                    self.name()
                ));
            }
        };
        match status.get_mut("jobs").and_then(Value::as_array_mut) {
            Some(jobs) => jobs.iter_mut().for_each(mark),
            None => mark(&mut status),
        }
        status
    }
}

/// Jobs a server leaves that are ready to run while no process runs one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    pub jobs: u64,
    pub kinds: Vec<String>,
    /// When the oldest became ready.
    pub since: String,
}

/// The ready jobs `mode` leaves that nothing takes, or `None` when there are
/// none or a process is running such a job (it takes the others in turn). A
/// job behind another job of its project is not ready.
pub fn waiting(db: &Connection, mode: ServeJobs) -> Result<Option<Waiting>> {
    let stamp = now();
    let running = rows(
        db,
        "SELECT DISTINCT kind FROM am_jobs WHERE state='running' AND lease_until>=?",
        [&stamp],
    )?;
    if running.iter().any(|row| mode.leaves(s(row, "kind"))) {
        return Ok(None);
    }
    let mut found: Option<Waiting> = None;
    for row in rows(
        db,
        "SELECT j.kind,count(*) AS jobs,min(CASE WHEN j.not_before>j.updated_at THEN j.not_before ELSE j.updated_at END) AS since \
         FROM am_jobs j WHERE j.state IN ('queued','retry') AND j.not_before<=? \
         AND NOT EXISTS (SELECT 1 FROM am_jobs r WHERE r.repository_id=j.repository_id AND r.state='running') \
         GROUP BY j.kind ORDER BY j.kind",
        params![stamp],
    )? {
        let kind = s(&row, "kind");
        // A kind no process of this edition runs is not this mode's doing.
        if !mode.leaves(kind) || jobs::permission(kind).is_err() {
            continue;
        }
        let since = s(&row, "since").to_string();
        let found = found.get_or_insert_with(|| Waiting {
            jobs: 0,
            kinds: Vec::new(),
            since: since.clone(),
        });
        found.jobs += row["jobs"].as_u64().unwrap_or(0);
        found.kinds.push(kind.to_string());
        found.since = found.since.clone().min(since);
    }
    Ok(found)
}

impl Waiting {
    /// Whether the oldest job has been ready for `long`.
    pub fn for_at_least(&self, long: Duration) -> bool {
        chrono::DateTime::parse_from_rfc3339(&self.since).is_ok_and(|since| {
            chrono::Utc::now()
                .signed_duration_since(since)
                .to_std()
                .is_ok_and(|waited| waited >= long)
        })
    }

    /// The server's notice, with the command that runs the jobs.
    pub fn notice(&self, mode: ServeJobs, directory: &Path) -> String {
        let (jobs, wait) = if self.jobs == 1 {
            ("job", "waits")
        } else {
            ("jobs", "wait")
        };
        format!(
            "graphicle: {} {jobs} ({}) {wait} since {} and no process runs {}: this server leaves them to another process (--jobs {}). Start one: graphicle --data-dir {} worker",
            self.jobs,
            self.kinds.join(", "),
            self.since,
            if self.jobs == 1 { "it" } else { "them" },
            mode.name(),
            directory.display()
        )
    }
}

/// Say on standard error when jobs `mode` leaves have waited
/// [`NOTICE_AFTER`] and nothing takes them: once, and again only after a
/// process took them and stopped.
pub async fn watch(store: Store, mode: ServeJobs) {
    let mut said = false;
    loop {
        tokio::time::sleep(CHECK_EVERY).await;
        let reader = store.clone();
        let found = tokio::task::spawn_blocking(move || reader.read(|db| waiting(db, mode))).await;
        match found {
            Ok(Ok(Some(found))) => {
                if !said && found.for_at_least(NOTICE_AFTER) {
                    eprintln!("{}", found.notice(mode, &store.directory));
                    said = true;
                }
            }
            Ok(Ok(None)) => said = false,
            Ok(Err(error)) => {
                eprintln!(
                    "graphicle: could not check for waiting jobs: {}",
                    error.message
                );
            }
            // The server is stopping.
            Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_is_one_of_three_words() {
        assert_eq!(ServeJobs::parse("").unwrap(), ServeJobs::All);
        assert_eq!(ServeJobs::parse("all").unwrap(), ServeJobs::All);
        assert_eq!(ServeJobs::parse(" no-graph ").unwrap(), ServeJobs::NoGraph);
        assert_eq!(ServeJobs::parse("none").unwrap(), ServeJobs::None);
        let refused = ServeJobs::parse("some").unwrap_err();
        assert!(refused.message.contains(ENV), "{}", refused.message);
        assert!(refused.message.contains("no-graph"), "{}", refused.message);
    }

    #[test]
    fn each_mode_leaves_its_jobs() {
        assert!(!ServeJobs::All.leaves("link") && !ServeJobs::All.leaves("embed"));
        assert!(ServeJobs::NoGraph.leaves("project") && ServeJobs::NoGraph.leaves("link"));
        assert!(!ServeJobs::NoGraph.leaves("embed"));
        assert!(ServeJobs::None.leaves("embed") && ServeJobs::None.leaves("link"));
        assert!(ServeJobs::All.starting().is_none());
        assert!(ServeJobs::NoGraph.starting().unwrap().contains("no-graph"));
    }

    #[test]
    fn a_queued_job_the_server_leaves_says_what_it_waits_for() {
        let job = |kind: &str, state: &str| json!({"kind": kind, "state": state});
        let listed = json!({"jobs": [job("link", "queued"), job("link", "running"), job("embed", "queued")]});
        assert_eq!(ServeJobs::All.explain(listed.clone()), listed);
        let said = ServeJobs::NoGraph.explain(listed);
        assert!(s(&said["jobs"][0], "waiting_for").contains("graphicle worker"));
        assert!(said["jobs"][1]["waiting_for"].is_null());
        assert!(said["jobs"][2]["waiting_for"].is_null());
        let one = ServeJobs::None.explain(job("embed", "retry"));
        assert!(s(&one, "waiting_for").contains("--jobs none"), "{one}");
        // A reason the job already has stays.
        let mut other = job("link", "queued");
        other["waiting_for"] = json!("another edition");
        assert_eq!(ServeJobs::NoGraph.explain(other.clone()), other);
    }
}
