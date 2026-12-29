// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/bitemporal.py
//! The history of a graph (Graphify 0.9.136): a log beside graph.json
//! (`history.json`) that keeps every fact each folded graph held, on three
//! axes.
//!
//! * **Valid time**: when a fact was true in the code, the time of the commit
//!   the graph was built from.
//! * **Transaction time**: when the fact was recorded.
//! * **Commit order**: the ordinal of the commit it was recorded for, which
//!   does not depend on dates.
//!
//! A fact is never deleted. One that stops being true gets an end to its
//! valid time, and a belief that is corrected gets an end to its transaction
//! time; every earlier version stays readable.
//!
//! Times are ISO 8601 text and are compared as text, as upstream compares
//! them; the ones the engine writes itself are all in UTC.
use crate::{
    Result,
    fsutil::split_lines,
    git_run::{CheckedGit, GitUse},
    process, python_compat, python_datetime, sections,
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    fmt,
    path::Path,
    process::Command,
    time::Duration,
};

pub use crate::bitemporal_sqlite::{Exported, Store, export_sqlite};

pub const SCHEMA: &str = "bitemporal-1";

/// Between the parts of an edge's key: the ASCII unit separator, which no
/// id, relation or path holds.
pub(crate) const SEPARATOR: char = '\x1f';

/// What does not count when a node, or an edge, is compared with its earlier
/// version: bookkeeping, what the key holds already, and the line, which
/// moves with the code around it. It is stored all the same.
const NODE_BOOKKEEPING: [&str; 5] = ["_origin", "_src", "_tgt", "id", "source_location"];
const EDGE_BOOKKEEPING: [&str; 6] = [
    "_origin",
    "_src",
    "_tgt",
    "source",
    "target",
    "source_location",
];

/// Which of two different facts about one node or edge stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Policy {
    /// The incoming one, always.
    #[default]
    TxLatest,
    /// The one with the higher confidence, then the higher weight; the
    /// incoming one when they are equal.
    Confidence,
    /// The one valid from the later time; the incoming one when equal.
    ValidLatest,
}

impl Policy {
    pub const ALL: [Self; 3] = [Self::TxLatest, Self::Confidence, Self::ValidLatest];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::TxLatest => "tx-latest",
            Self::Confidence => "confidence",
            Self::ValidLatest => "valid-latest",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|policy| policy.as_str() == name)
    }
}

/// The transaction time: now, in UTC. `GRAPHICLE_NOW` (an ISO 8601 time,
/// taken as UTC without an offset) sets it, so that a build can be repeated
/// to the byte; a value that is no time is ignored.
pub fn now_iso() -> String {
    std::env::var("GRAPHICLE_NOW")
        .ok()
        .and_then(|text| python_datetime::parse(&text)?.to_utc())
        .unwrap_or_else(python_datetime::DateTime::now)
        .isoformat()
}

/// The folder git is asked in for `path`.
fn folder_of(path: &Path) -> &Path {
    let folder = if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    if folder.as_os_str().is_empty() {
        Path::new(".")
    } else {
        folder
    }
}

/// The committer time of `HEAD` in the repository that holds `path`, in UTC:
/// the valid time of a graph built from it. `None` outside a repository and
/// where git may not be started.
pub fn git_commit_time(path: &Path) -> Option<String> {
    let git = CheckedGit::open(folder_of(path), GitUse::Read).ok()?;
    let mut command = git.command(Command::new("git"));
    command.args(["show", "-s", "--format=%cI", "HEAD"]);
    let out = process::capture(&mut command, Duration::from_secs(10)).ok()?;
    let stamp = String::from_utf8(out.success.then_some(out.stdout)?).ok()?;
    let time = python_datetime::parse(stamp.trim())?.to_utc()?;
    Some(time.isoformat())
}

/// The full name of the commit `HEAD` is at in the repository that holds
/// `path`.
pub fn git_head_sha(path: &Path) -> Option<String> {
    crate::export::git_head(Some(folder_of(path))).filter(|sha| !sha.is_empty())
}

/// A field that is text.
pub(crate) fn text<'v>(record: &'v Value, key: &str) -> Option<&'v str> {
    record.get(key).and_then(Value::as_str)
}

/// A field printed or used as a key: Python's `str()` of it.
fn spelled(value: Option<&Value>) -> String {
    value.map(python_compat::string).unwrap_or_default()
}

/// `edge_key`: source, target and relation. The stored direction
/// (`_src`, `_tgt`) goes before the endpoints' order.
pub fn edge_key(edge: &Value) -> String {
    let end = |stored: &str, plain: &str| spelled(edge.get(stored).or_else(|| edge.get(plain)));
    format!(
        "{}{SEPARATOR}{}{SEPARATOR}{}",
        end("_src", "source"),
        end("_tgt", "target"),
        spelled(edge.get("relation"))
    )
}

/// Python's `==` of two JSON values: `1`, `1.0` and `true` are equal, and
/// the order of an object's keys does not count.
fn equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => same_fact(a, b, &[]),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| equal(a, b))
        }
        _ => match (python_compat::scalar_key(a), python_compat::scalar_key(b)) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        },
    }
}

/// Whether two records are equal without the keys in `skipped`.
fn same_fact(a: &Map<String, Value>, b: &Map<String, Value>, skipped: &[&str]) -> bool {
    let counts = |key: &&String| !skipped.contains(&key.as_str());
    a.keys().filter(counts).count() == b.keys().filter(counts).count()
        && a.iter()
            .filter(|(key, _)| counts(key))
            .all(|(key, value)| b.get(key).is_some_and(|other| equal(value, other)))
}

/// `_rank`: how sure a fact is, then its weight.
fn rank(attrs: &Value) -> (u8, f64) {
    let confidence = match text(attrs, "confidence") {
        Some("EXTRACTED") => 2,
        Some("INFERRED") => 1,
        _ => 0,
    };
    let weight = match attrs.get("weight") {
        Some(Value::Number(weight)) => weight.as_f64(),
        Some(Value::Bool(weight)) => Some(f64::from(u8::from(*weight))),
        Some(Value::String(weight)) => crate::build_normalize::python_float(weight),
        _ => None,
    };
    (confidence, weight.unwrap_or(0.0))
}

/// `incoming_wins`: whether `incoming`, valid from `valid_time`, replaces
/// the fact the version `current` holds.
fn incoming_wins(current: &Value, incoming: &Value, valid_time: &str, policy: Policy) -> bool {
    match policy {
        Policy::TxLatest => true,
        Policy::Confidence => rank(incoming) >= rank(&current["attrs"]),
        Policy::ValidLatest => valid_time >= text(current, "valid_from").unwrap_or(""),
    }
}

/// What folding a graph into the history did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct IngestReport {
    /// Facts not seen before.
    pub added: usize,
    /// Facts that came back after they had gone.
    pub reappeared: usize,
    /// Facts that changed with a later valid time.
    pub revised: usize,
    /// Facts corrected for the same valid time.
    pub superseded: usize,
    pub unchanged: usize,
    /// Facts the graph no longer holds.
    pub tombstoned: usize,
    /// Different facts that the policy did not let in.
    pub kept_existing: usize,
}

/// How a graph is folded into the history.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ingest<'a> {
    /// The transaction time when there is none.
    pub valid_time: Option<&'a str>,
    /// Now when there is none.
    pub tx_time: Option<&'a str>,
    pub policy: Policy,
    /// The graph is a part: a fact it lacks has not gone.
    pub partial: bool,
    /// The commit the graph was built from.
    pub commit: Option<&'a str>,
}

/// Which state of the graph is asked for: at a commit, else at the times
/// given (now for the one left out), else the current one.
#[derive(Clone, Copy, Debug, Default)]
pub struct View<'a> {
    pub sha: Option<&'a str>,
    pub valid_at: Option<&'a str>,
    pub tx_at: Option<&'a str>,
}

/// A [`View`] with its commit found and its times filled in.
#[derive(Clone, Debug)]
pub(crate) enum Slice {
    Commit(i64),
    Instant { valid: String, tx: String },
    Live,
}

impl Slice {
    /// `find` gives a commit's ordinal.
    pub(crate) fn of(
        view: &View,
        find: impl FnOnce(&str) -> std::result::Result<i64, Lookup>,
    ) -> std::result::Result<Self, Lookup> {
        Ok(match view.sha {
            Some(sha) => Self::Commit(find(sha)?),
            None if view.valid_at.is_some() || view.tx_at.is_some() => {
                Self::instant(view.valid_at, view.tx_at)
            }
            None => Self::Live,
        })
    }

    /// An empty time is now, as upstream.
    pub(crate) fn instant(valid_at: Option<&str>, tx_at: Option<&str>) -> Self {
        let now = now_iso();
        let or_now = |time: Option<&str>| {
            let given = time.filter(|time| !time.is_empty());
            given.unwrap_or(&now).to_owned()
        };
        Self::Instant {
            valid: or_now(valid_at),
            tx: or_now(tx_at),
        }
    }

    /// The version this state shows: the last recorded of those that fit,
    /// and the first of several recorded together.
    fn pick<'h>(&self, versions: &'h [Value]) -> Option<&'h Value> {
        fn last<'h, K: PartialOrd>(
            versions: impl Iterator<Item = &'h Value>,
            key: impl Fn(&'h Value) -> K,
        ) -> Option<&'h Value> {
            versions.reduce(|best, next| if key(next) > key(best) { next } else { best })
        }
        // Whether `at` is in the half-open interval between two times.
        let within = |version: &Value, from: &str, to: &str, at: &str| {
            text(version, from).is_none_or(|from| from <= at)
                && text(version, to).is_none_or(|to| at < to)
        };
        match self {
            Self::Commit(seq) => {
                let from = |version: &Value| version.get("commit_from").and_then(Value::as_i64);
                let to = |version: &Value| version.get("commit_to").and_then(Value::as_i64);
                last(
                    versions.iter().filter(|version| {
                        from(version).is_some_and(|from| from <= *seq)
                            && to(version).is_none_or(|to| *seq < to)
                    }),
                    from,
                )
            }
            Self::Instant { valid, tx } => last(
                versions.iter().filter(|version| {
                    within(version, "valid_from", "valid_to", valid)
                        && within(version, "tx_from", "tx_to", tx)
                }),
                |version| text(version, "tx_from").unwrap_or(""),
            ),
            Self::Live => versions.iter().find(|version| is_live(version)),
        }
    }
}

/// `_live`: valid now and believed now. At most one version of a fact is.
fn is_live(version: &Value) -> bool {
    let open = |key| version.get(key).is_none_or(Value::is_null);
    open("tx_to") && open("valid_to")
}

/// Why a question about a commit has no answer.
#[derive(Debug)]
pub enum Lookup {
    /// No recorded commit has this name.
    Missing(String),
    /// Several do; their short names.
    Ambiguous(String, Vec<String>),
    Failed(crate::Error),
}

impl fmt::Display for Lookup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(sha) => {
                // Python prints a KeyError as the repr of its message.
                let message = format!(
                    "no ingested commit matches {}",
                    python_compat::repr_string(sha)
                );
                f.write_str(&python_compat::repr_string(&message))
            }
            Self::Ambiguous(sha, found) => write!(
                f,
                "ambiguous commit {}: matches {}",
                python_compat::repr_string(sha),
                found.join(", ")
            ),
            Self::Failed(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Lookup {}

impl From<crate::Error> for Lookup {
    fn from(error: crate::Error) -> Self {
        Self::Failed(error)
    }
}

impl From<Lookup> for crate::Error {
    fn from(lookup: Lookup) -> Self {
        match lookup {
            Lookup::Failed(error) => error,
            other => Self::InvalidInput(other.to_string()),
        }
    }
}

/// The first twelve characters of a commit's name.
pub(crate) fn short(sha: &str) -> String {
    sha.chars().take(12).collect()
}

/// The last ordinal recorded for `sha` among the commits that match it
/// (ordinal and full name).
pub(crate) fn choose_commit(
    sha: &str,
    matches: &[(i64, String)],
) -> std::result::Result<i64, Lookup> {
    let names: BTreeSet<&str> = matches.iter().map(|(_, name)| name.as_str()).collect();
    if names.len() > 1 {
        let mut found: Vec<String> = names.into_iter().map(short).collect();
        found.sort();
        return Err(Lookup::Ambiguous(sha.to_owned(), found));
    }
    matches
        .iter()
        .map(|(seq, _)| *seq)
        .max()
        .ok_or_else(|| Lookup::Missing(sha.to_owned()))
}

/// Line of a citation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CitedLine {
    pub n: i64,
    pub line: String,
}

/// The source lines behind one fact, or the reason there are none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Citation {
    pub kind: &'static str,
    pub entity: String,
    pub file: Option<String>,
    pub line: Option<i64>,
    pub text: Option<Vec<CitedLine>>,
    /// `worktree`, or the short name of the commit the text was read at.
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}

/// One version of a fact.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TimelineRow {
    pub kind: &'static str,
    pub entity: String,
    pub valid_from: Option<String>,
    pub valid_to: Option<String>,
    pub tx_from: Option<String>,
    pub tx_to: Option<String>,
    pub confidence: Option<Value>,
    pub relation: Option<Value>,
    /// Still believed.
    pub open: bool,
}

/// A node with the edges that touch it and the nodes at their other ends.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Neighborhood {
    pub node: Option<Value>,
    pub edges: Vec<Value>,
    pub neighbors: Vec<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Stats {
    pub schema: String,
    pub node_entities: usize,
    pub node_versions: usize,
    pub node_live: usize,
    pub node_tombstoned: usize,
    pub edge_entities: usize,
    pub edge_versions: usize,
    pub edge_live: usize,
    pub edge_tombstoned: usize,
    pub commits: usize,
}

/// `_parse_loc`: the first and last line `L12` or `L12-L20` names.
pub fn parse_location(location: &str) -> Option<(i64, i64)> {
    let mut numbers = location
        .split(|c: char| !c.is_ascii_digit())
        .filter(|run| !run.is_empty())
        .map(|run| run.parse().unwrap_or(i64::MAX));
    let start = numbers.next()?;
    let end = numbers.next().unwrap_or(start);
    Some((start.min(end), start.max(end)))
}

/// A graph in the form of graph.json.
pub(crate) fn node_link(nodes: Vec<Value>, links: Vec<Value>) -> Value {
    json!({"nodes": nodes, "links": links, "directed": true, "multigraph": false})
}

/// The records of a graph by key: a key's first place, its last record.
struct Incoming<'g> {
    records: Vec<(String, &'g Value)>,
    places: HashMap<String, usize>,
}

impl<'g> Incoming<'g> {
    fn new() -> Self {
        Self {
            records: vec![],
            places: HashMap::new(),
        }
    }

    fn put(&mut self, key: String, record: &'g Value) {
        if let Some(&place) = self.places.get(&key) {
            self.records[place].1 = record;
        } else {
            self.places.insert(key.clone(), self.records.len());
            self.records.push((key, record));
        }
    }
}

/// The records under `key` in `graph`; none when there is no such key.
fn records<'g>(graph: &'g Value, key: &str) -> Result<&'g [Value]> {
    let list = match graph.get(key) {
        None => return Ok(&[]),
        // `graph.get("links") or []`
        Some(Value::Null) if key != "nodes" => return Ok(&[]),
        Some(value) => value.as_array(),
    };
    list.filter(|list| list.iter().all(Value::is_object))
        .map(Vec::as_slice)
        .ok_or_else(|| format!("the graph's {key} are not a list of records").into())
}

/// The one time and ordinal a graph is folded in at.
struct Moment<'a> {
    valid_time: &'a str,
    tx_time: &'a str,
    seq: Option<i64>,
}

impl Moment<'_> {
    fn version(&self, attrs: &Value) -> Value {
        let mut version = json!({
            "valid_from": self.valid_time, "valid_to": null,
            "tx_from": self.tx_time, "tx_to": null,
            "attrs": attrs,
        });
        if let Some(seq) = self.seq {
            version["commit_from"] = seq.into();
            version["commit_to"] = Value::Null;
        }
        version
    }

    /// Ends `version`: its valid time (`valid_to`) or the belief (`tx_to`),
    /// and its commits if it has any.
    fn close(&self, version: &mut Value, end: &str) {
        let at = if end == "tx_to" {
            self.tx_time
        } else {
            self.valid_time
        };
        version[end] = at.into();
        if let Some(seq) = self.seq
            && version.get("commit_from").is_some()
            && version.get("commit_to").is_none_or(Value::is_null)
        {
            version["commit_to"] = seq.into();
        }
    }
}

/// `_ingest_bucket`: folds the nodes, or the edges, into their versions.
fn fold(
    bucket: &mut Map<String, Value>,
    incoming: &Incoming,
    at: &Moment,
    how: &Ingest,
    bookkeeping: &[&str],
    report: &mut IngestReport,
) {
    for (key, attrs) in &incoming.records {
        let Value::Array(versions) = bucket.entry(key.as_str()).or_insert_with(|| json!([])) else {
            continue;
        };
        let Some(current) = versions.iter_mut().find(|version| is_live(version)) else {
            // New, or back after it had gone: a new interval either way. The
            // closed one is not opened again, as the fact was absent between.
            if versions.is_empty() {
                report.added += 1;
            } else {
                report.reappeared += 1;
            }
            versions.push(at.version(attrs));
            continue;
        };
        let same = current["attrs"]
            .as_object()
            .zip(attrs.as_object())
            .is_some_and(|(old, new)| same_fact(old, new, bookkeeping));
        if same {
            report.unchanged += 1;
            continue;
        }
        if !incoming_wins(current, attrs, at.valid_time, how.policy) {
            report.kept_existing += 1;
            continue;
        }
        if at.valid_time > text(current, "valid_from").unwrap_or("") {
            // The code changed: the old fact was true until now, and is
            // still believed for that time.
            at.close(current, "valid_to");
            report.revised += 1;
        } else {
            // Another answer for the same code: the old one was wrong.
            at.close(current, "tx_to");
            report.superseded += 1;
        }
        versions.push(at.version(attrs));
    }
    if how.partial {
        return;
    }
    for (key, versions) in bucket.iter_mut() {
        if incoming.places.contains_key(key) {
            continue;
        }
        let versions = versions.as_array_mut().into_iter().flatten();
        for version in versions.filter(|version| is_live(version)).take(1) {
            at.close(version, "valid_to");
            report.tombstoned += 1;
        }
    }
}

/// The log: for every node id and edge key its versions, and the commits
/// recorded.
#[derive(Clone, Debug, PartialEq)]
pub struct History {
    data: Map<String, Value>,
}

impl Default for History {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether `data` has the parts a history has, of the types it has them in,
/// so that nothing after [`History::load`] meets another.
fn is_history(data: &Map<String, Value>) -> bool {
    let time = |record: &Value, key: &str| {
        record
            .get(key)
            .is_none_or(|time| time.is_string() || time.is_null())
    };
    let ordinal = |record: &Value, key: &str| {
        record
            .get(key)
            .is_none_or(|seq| seq.is_i64() || seq.is_null())
    };
    let version = |version: &Value| {
        version.get("attrs").is_some_and(Value::is_object)
            && ["valid_from", "valid_to", "tx_from", "tx_to"]
                .iter()
                .all(|key| time(version, key))
            && ["commit_from", "commit_to"]
                .iter()
                .all(|key| ordinal(version, key))
    };
    let bucket = |key: &str| {
        data.get(key).and_then(Value::as_object).is_some_and(|all| {
            all.values().all(|versions| {
                versions
                    .as_array()
                    .is_some_and(|versions| versions.iter().all(version))
            })
        })
    };
    let commit = |commit: &Value| {
        commit.get("seq").is_some_and(Value::is_i64)
            && commit.get("sha").is_some_and(Value::is_string)
            && ["short", "valid_time", "tx_time"]
                .iter()
                .all(|key| time(commit, key))
    };
    let commits = match data.get("commits") {
        None => true,
        Some(commits) => commits
            .as_array()
            .is_some_and(|commits| commits.iter().all(commit)),
    };
    bucket("nodes") && bucket("edges") && commits
}

impl History {
    pub fn new() -> Self {
        let data = json!({"schema": SCHEMA, "nodes": {}, "edges": {}, "commits": []});
        let Value::Object(data) = data else {
            unreachable!("an object literal")
        };
        Self { data }
    }

    /// The history at `path`; an empty one when there is no file. It can
    /// come with the repository: it is not read through a link to another
    /// machine, nor past the size limit of a graph file, unless the engine
    /// wrote it itself.
    pub fn load(path: &Path) -> Result<Self> {
        crate::stored_paths::check_graph_file(path)?;
        if !path.exists() {
            return Ok(Self::new());
        }
        if crate::security::check_own_graph_size_cap(path).is_err() {
            // The longer message is about graph.json.
            crate::security::check_graph_file_size_cap(path)?;
        }
        let raw = std::fs::read(path).map_err(crate::Error::from)?;
        let data: Value = serde_json::from_slice(&raw).map_err(|error| {
            crate::Error::InvalidInput(format!("Cannot read {}: {error}", path.display()))
        })?;
        match data {
            Value::Object(mut data) if is_history(&data) => {
                data.entry("schema").or_insert_with(|| SCHEMA.into());
                data.entry("commits").or_insert_with(|| json!([]));
                Ok(Self { data })
            }
            _ => Err(crate::Error::InvalidInput(format!(
                "{} is not a bitemporal history file",
                path.display()
            ))),
        }
    }

    /// Writes the history to a file the user named.
    pub fn save(&self, path: &Path) -> Result<()> {
        crate::paths::write_json_atomic_compact(path, &self.data, true).map_err(Into::into)
    }

    /// Writes the history into Graphicle's output folder, where a link that
    /// came with the repository is replaced, not written through.
    pub fn save_in_output(&self, path: &Path) -> Result<()> {
        crate::stored_paths::check_output_folder(path.parent().unwrap_or(Path::new("")))?;
        crate::paths::write_output_json_with(path, &self.data, None, true, true).map_err(Into::into)
    }

    /// The history as history.json holds it.
    pub fn as_map(&self) -> &Map<String, Value> {
        &self.data
    }

    /// The versions of every node (`nodes`) or edge (`edges`), by key.
    pub(crate) fn versions(&self, kind: &str) -> impl Iterator<Item = (&str, &[Value])> {
        let bucket = self.data.get(kind).and_then(Value::as_object);
        bucket.into_iter().flatten().map(|(key, versions)| {
            let versions = versions.as_array().map_or(&[][..], Vec::as_slice);
            (key.as_str(), versions)
        })
    }

    fn versions_of(&self, kind: &str, key: &str) -> &[Value] {
        let versions = self.data.get(kind).and_then(|bucket| bucket.get(key));
        versions
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice)
    }

    pub(crate) fn commits(&self) -> &[Value] {
        let commits = self.data.get("commits").and_then(Value::as_array);
        commits.map_or(&[], Vec::as_slice)
    }

    /// Folds `graph` (as graph.json holds it) into the history. Nothing is
    /// changed when it is not a graph.
    pub fn ingest(&mut self, graph: &Value, how: &Ingest) -> Result<IngestReport> {
        if !graph.is_object() {
            return Err("the graph is not a JSON object".into());
        }
        let mut nodes = Incoming::new();
        for node in records(graph, "nodes")? {
            if let Some(id) = node
                .get("id")
                .filter(|id| crate::build_normalize::truthy(id))
            {
                nodes.put(python_compat::string(id), node);
            }
        }
        let mut edges = Incoming::new();
        let key = if graph.get("links").is_some() {
            "links"
        } else {
            "edges"
        };
        for edge in records(graph, key)? {
            edges.put(edge_key(edge), edge);
        }
        let given = |time: Option<&str>| time.filter(|time| !time.is_empty()).map(str::to_owned);
        let tx_time = given(how.tx_time).unwrap_or_else(now_iso);
        let valid_time = given(how.valid_time).unwrap_or_else(|| tx_time.clone());
        let mut at = Moment {
            valid_time: &valid_time,
            tx_time: &tx_time,
            seq: None,
        };
        if let Some(sha) = how.commit.filter(|sha| !sha.is_empty())
            && let Some(Value::Array(commits)) = self.data.get_mut("commits")
        {
            let seq = i64::try_from(commits.len()).unwrap_or(i64::MAX);
            commits.push(json!({
                "seq": seq, "sha": sha, "short": short(sha),
                "valid_time": valid_time, "tx_time": tx_time,
            }));
            at.seq = Some(seq);
        }
        let mut report = IngestReport::default();
        for (kind, incoming, bookkeeping) in [
            ("nodes", &nodes, &NODE_BOOKKEEPING[..]),
            ("edges", &edges, &EDGE_BOOKKEEPING[..]),
        ] {
            if let Some(Value::Object(bucket)) = self.data.get_mut(kind) {
                fold(bucket, incoming, &at, how, bookkeeping, &mut report);
            }
        }
        Ok(report)
    }

    /// `_resolve_commit_seq`: the ordinal of the last graph folded in for
    /// the commit `sha`, a full name or at least its first four characters.
    fn commit_seq(&self, sha: &str) -> std::result::Result<i64, Lookup> {
        let long_enough = sha.chars().count() >= 4;
        let matches: Vec<(i64, String)> = self
            .commits()
            .iter()
            .filter_map(|commit| {
                let name = text(commit, "sha")?;
                (name == sha || long_enough && name.starts_with(sha))
                    .then(|| Some((commit.get("seq")?.as_i64()?, name.to_owned())))?
            })
            .collect();
        choose_commit(sha, &matches)
    }

    fn slice(&self, view: &View) -> std::result::Result<Slice, Lookup> {
        Slice::of(view, |sha| self.commit_seq(sha))
    }

    fn materialize(&self, slice: &Slice) -> Value {
        let shown = |kind| {
            self.versions(kind)
                .filter_map(|(_, versions)| slice.pick(versions))
                .map(|version| version["attrs"].clone())
                .collect()
        };
        node_link(shown("nodes"), shown("edges"))
    }

    /// The graph as it was at the valid time `valid_at`, as it was known at
    /// the transaction time `tx_at`; now for the one left out.
    pub fn as_of(&self, valid_at: Option<&str>, tx_at: Option<&str>) -> Value {
        self.materialize(&Slice::instant(valid_at, tx_at))
    }

    /// The graph as it was folded in for the commit `sha`, whatever the
    /// commits' dates. Facts folded in without a commit have no part in it.
    pub fn at_commit(&self, sha: &str) -> std::result::Result<Value, Lookup> {
        Ok(self.materialize(&Slice::Commit(self.commit_seq(sha)?)))
    }

    /// The nodes whose id or label is `selector` and the edges whose key
    /// holds it: the kind, the key, the last label and the versions.
    fn selected<'h>(
        &'h self,
        selector: &'h str,
    ) -> impl Iterator<Item = (&'static str, &'h str, Option<&'h Value>, &'h [Value])> {
        let nodes = self.versions("nodes").filter_map(move |(id, versions)| {
            let label = versions.last().and_then(|last| last["attrs"].get("label"));
            (selector == id || label.and_then(Value::as_str) == Some(selector))
                .then_some(("node", id, label, versions))
        });
        let edges = self.versions("edges").filter_map(move |(key, versions)| {
            key.contains(selector)
                .then_some(("edge", key, None, versions))
        });
        nodes.chain(edges)
    }

    /// Every version of the facts `selector` names (a node's id or label, or
    /// a part of an edge's key), by fact and then by transaction time.
    pub fn timeline(&self, selector: &str) -> Vec<TimelineRow> {
        let mut rows: Vec<TimelineRow> = self
            .selected(selector)
            .flat_map(|(kind, key, _, versions)| {
                let entity = arrows(key);
                versions.iter().map(move |version| {
                    let time = |key| text(version, key).map(str::to_owned);
                    TimelineRow {
                        kind,
                        entity: entity.clone(),
                        valid_from: time("valid_from"),
                        valid_to: time("valid_to"),
                        tx_from: time("tx_from"),
                        tx_to: time("tx_to"),
                        confidence: version["attrs"].get("confidence").cloned(),
                        relation: version["attrs"].get("relation").cloned(),
                        open: version.get("tx_to").is_none_or(Value::is_null),
                    }
                })
            })
            .collect();
        let recorded = |row: &TimelineRow| row.tx_from.clone().unwrap_or_default();
        rows.sort_by(|a, b| {
            a.entity
                .cmp(&b.entity)
                .then_with(|| recorded(a).cmp(&recorded(b)))
        });
        rows
    }

    /// The source lines behind the facts `selector` names, fifty at most,
    /// with `context` lines on each side: read at the commit of `view`, else
    /// from the files in `repo` as they are.
    pub fn cite(
        &self,
        selector: &str,
        repo: &Path,
        view: &View,
        context: i64,
    ) -> std::result::Result<Vec<Citation>, Lookup> {
        const MOST: usize = 50;
        let slice = self.slice(view)?;
        let commit = match slice {
            Slice::Commit(seq) => self
                .commits()
                .iter()
                .find(|commit| commit.get("seq").and_then(Value::as_i64) == Some(seq))
                .and_then(|commit| text(commit, "sha")),
            _ => None,
        };
        let mut sources = Sources::new(repo, commit);
        let source = commit.map_or_else(|| "worktree".to_owned(), short);
        Ok(self
            .selected(selector)
            .take(MOST)
            .map(|(kind, key, label, versions)| {
                let label = label.filter(|label| crate::build_normalize::truthy(label));
                let mut cited = Citation {
                    kind,
                    entity: label.map_or_else(|| arrows(key), python_compat::string),
                    file: None,
                    line: None,
                    text: None,
                    source: None,
                    reason: None,
                };
                let Some(version) = slice.pick(versions) else {
                    cited.reason = Some("not present in this view");
                    return cited;
                };
                let field = |key: &str| {
                    let value = version["attrs"].get(key);
                    value
                        .filter(|value| crate::build_normalize::truthy(value))
                        .map(python_compat::string)
                };
                let span = field("source_location").and_then(|at| parse_location(&at));
                cited.file = field("source_file");
                cited.line = span.map(|(start, _)| start);
                cited.source = Some(source.clone());
                let (Some(file), Some(span)) = (&cited.file, span) else {
                    cited.reason = Some("no source location recorded");
                    return cited;
                };
                match sources.lines(file, span, context) {
                    Ok(lines) => cited.text = Some(lines),
                    Err(reason) => cited.reason = Some(reason),
                }
                cited
            })
            .collect())
    }

    /// The node `id` with its edges and neighbours in `view`.
    pub fn neighbors(&self, id: &str, view: &View) -> std::result::Result<Neighborhood, Lookup> {
        let slice = self.slice(view)?;
        let mut found = Neighborhood::default();
        let mut others = BTreeSet::new();
        for (key, versions) in self.versions("edges") {
            let Some(other) = other_end(key, id) else {
                continue;
            };
            if let Some(version) = slice.pick(versions) {
                found.edges.push(version["attrs"].clone());
                others.insert(other);
            }
        }
        let shown = |id: &str| slice.pick(self.versions_of("nodes", id));
        let attrs = |version: &Value| version["attrs"].clone();
        found.node = shown(id).map(attrs);
        found.neighbors = others.into_iter().filter_map(shown).map(attrs).collect();
        Ok(found)
    }

    pub fn stats(&self) -> Stats {
        let count = |kind| {
            self.versions(kind)
                .fold((0, 0, 0), |(entities, all, live), (_, versions)| {
                    let is = versions.iter().any(is_live);
                    (entities + 1, all + versions.len(), live + usize::from(is))
                })
        };
        let (node_entities, node_versions, node_live) = count("nodes");
        let (edge_entities, edge_versions, edge_live) = count("edges");
        Stats {
            schema: spelled(self.data.get("schema")),
            node_entities,
            node_versions,
            node_live,
            node_tombstoned: node_entities - node_live,
            edge_entities,
            edge_versions,
            edge_live,
            edge_tombstoned: edge_entities - edge_live,
            commits: self.commits().len(),
        }
    }
}

/// An edge's key as it is printed; a node's id stays as it is.
fn arrows(key: &str) -> String {
    key.replace(SEPARATOR, " -> ")
}

/// The other end of the edge with the key `key` when it touches `id`.
pub(crate) fn other_end<'k>(key: &'k str, id: &str) -> Option<&'k str> {
    let mut parts = key.split(SEPARATOR);
    let (source, target) = (parts.next()?, parts.next()?);
    if source == id {
        Some(target)
    } else {
        (target == id).then_some(source)
    }
}

const ABSENT_AT_COMMIT: &str = "file absent at that commit";
const ABSENT: &str = "file not found in work tree";
const PAST_END: &str = "line past end of file at that commit";
const MAY_HOLD_SECRETS: &str = "not shown: a file of this name can hold secrets";
const TOO_LARGE: &str = "file too large to read";
const NO_GIT: &str = "git is not run in this repository";
const NO_COMMIT_NAME: &str = "the recorded commit name is not one of git's";

/// The files citations are read from. The names come from a graph, which a
/// repository can ship, so a file is read as the lookup commands read one:
/// nothing outside the folder, on another machine or of a name that holds
/// secrets, nothing over the size limit, and secrets in a line are masked.
struct Sources<'a> {
    repo: &'a Path,
    commit: Option<&'a str>,
    git: Option<std::result::Result<CheckedGit, String>>,
    read: HashMap<String, std::result::Result<Vec<String>, &'static str>>,
}

impl<'a> Sources<'a> {
    fn new(repo: &'a Path, commit: Option<&'a str>) -> Self {
        Self {
            repo,
            commit,
            git: None,
            read: HashMap::new(),
        }
    }

    fn lines(
        &mut self,
        file: &str,
        (start, end): (i64, i64),
        context: i64,
    ) -> std::result::Result<Vec<CitedLine>, &'static str> {
        if !self.read.contains_key(file) {
            let read = match self.commit {
                Some(sha) => self.at_commit(file, sha),
                None => self.in_work_tree(file),
            };
            let lines = read.map(|text| split_lines(&text).map(str::to_owned).collect());
            self.read.insert(file.to_owned(), lines);
        }
        let lines = self.read[file].as_ref().map_err(|reason| *reason)?;
        let length = i64::try_from(lines.len()).unwrap_or(i64::MAX);
        let first = start.saturating_sub(context).max(1);
        let last = end.saturating_add(context).min(length);
        if first > length {
            return Err(PAST_END);
        }
        Ok((first..=last)
            .filter_map(|n| {
                let line = lines.get(usize::try_from(n - 1).ok()?)?;
                Some(CitedLine {
                    n,
                    line: crate::terse::clean(line),
                })
            })
            .collect())
    }

    fn in_work_tree(&self, file: &str) -> std::result::Result<String, &'static str> {
        if crate::detect_types::is_sensitive(Path::new(file)) {
            return Err(MAY_HOLD_SECRETS);
        }
        let path = sections::resolve_inside(file, self.repo).ok_or(ABSENT)?;
        sections::read_bounded(&path).map_err(|error| match error.kind() {
            std::io::ErrorKind::InvalidData => TOO_LARGE,
            _ => ABSENT,
        })
    }

    /// `_blob_lines_at`: the file as the commit `sha` has it, by its path
    /// from the folder asked about, not from the top of the repository.
    fn at_commit(&mut self, file: &str, sha: &str) -> std::result::Result<String, &'static str> {
        let path = Path::new(file);
        let below = path
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
        if !below || crate::fsutil::is_unc_like(path) {
            return Err(ABSENT_AT_COMMIT);
        }
        if crate::detect_types::is_sensitive(path) {
            return Err(MAY_HOLD_SECRETS);
        }
        // The name comes from the history. One that git could take for an
        // option, a range or another expression is not given to it.
        let plain = |c: char| c.is_ascii_alphanumeric() || "._/-".contains(c);
        if sha.starts_with('-') || sha.contains("..") || !sha.chars().all(plain) {
            return Err(NO_COMMIT_NAME);
        }
        let repo = self.repo;
        let git = self
            .git
            .get_or_insert_with(|| CheckedGit::open(folder_of(repo), GitUse::Contents))
            .as_ref()
            .map_err(|_| NO_GIT)?;
        // `cat-file` gives the bytes as they are stored: no conversion that
        // a repository can configure is run.
        let ask = |what: &str| {
            let mut command = git.command(Command::new("git"));
            command.args(["cat-file", what, &format!("{sha}:./{file}")]);
            process::capture(&mut command, Duration::from_secs(15))
                .ok()
                .filter(|out| out.success)
                .map(|out| out.stdout)
                .ok_or(ABSENT_AT_COMMIT)
        };
        let size = String::from_utf8_lossy(&ask("-s")?).trim().parse::<u64>();
        if size.map_err(|_| ABSENT_AT_COMMIT)? > sections::MAX_READ_BYTES {
            return Err(TOO_LARGE);
        }
        ask("blob").map(|raw| sections::source_text(&raw))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_location_names_its_first_and_last_line() {
        assert_eq!(parse_location("L123"), Some((123, 123)));
        assert_eq!(parse_location("L123-L130"), Some((123, 130)));
        assert_eq!(parse_location("L130-L123"), Some((123, 130)));
        assert_eq!(parse_location(""), None);
        assert_eq!(parse_location("no-digits"), None);
        assert_eq!(
            parse_location("L99999999999999999999"),
            Some((i64::MAX, i64::MAX))
        );
    }

    #[test]
    fn values_are_compared_as_python_compares_them() {
        let same = |a: Value, b: Value| equal(&a, &b) && equal(&b, &a);
        assert!(same(json!(1), json!(1.0)));
        assert!(same(json!(true), json!(1)));
        assert!(same(json!({"a": 1, "b": [2]}), json!({"b": [2.0], "a": 1})));
        assert!(!same(json!("1"), json!(1)));
        assert!(!same(json!(null), json!(0)));
        assert!(!same(json!({"a": null}), json!({})));
        assert!(!same(json!([1, 2]), json!([2, 1])));
    }

    #[test]
    fn the_first_of_versions_recorded_together_is_shown() {
        let version = |label: &str| {
            json!({"valid_from": "2026", "valid_to": null, "tx_from": "2026",
                   "tx_to": null, "attrs": {"label": label}})
        };
        let versions = [version("a"), version("b")];
        let shown = Slice::instant(Some("2027"), Some("2027")).pick(&versions);
        assert_eq!(shown.unwrap()["attrs"]["label"], "a");
    }
}
