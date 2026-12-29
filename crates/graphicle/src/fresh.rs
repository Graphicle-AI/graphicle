//! Freshness: answers come from what is in
//! the folder now. Before `ask`, `context`, `status` and every MCP tool call
//! on a folder-backed project, [`ensure`] runs a cheap change check. A few
//! changed files ([`REFRESH_LIMIT`]) are synced before the answer, through
//! the same sync `graphicle sync` runs, and the code graph follows as it
//! does after `graphicle sync`; more changes, or a folder whose sync is slow, give a
//! stale note instead. `graphicle sync . --quiet` ([`sync_quiet`]), which the
//! git hooks run, does nothing when nothing changed.
//!
//! The check ([`check`]):
//! - every completed folder sync records, with its folder
//!   (`repo_folders.freshness`), the snapshot it produced, the time its scan
//!   started and, in a git repository, a signature of the folder's git
//!   state: HEAD and `git status --porcelain` with each listed file's size
//!   and times ([`mark`], [`record`]);
//! - in a git repository whose signature still matches, nothing changed:
//!   one `git status`;
//! - otherwise a bounded scan with the sync's own walk counts the files
//!   whose inode changed after that time (the change time, which every write
//!   moves and no tool can set back) and the synced files that are gone.
//!
//! Conversation-only projects, projects created over HTTP and PR scratch
//! projects have no folder and are never touched. `freshness` in the
//! configuration (`auto`, the default, or `off`) or `GRAPHICLE_FRESHNESS`
//! turns it off. Machine output gains a `folder_freshness` object only when
//! a refresh synced something or the data is stale. (`freshness` was taken:
//! `context`, `status` and the graph replies already carry the reviewed
//! memory's staleness under that name.)
use crate::db::{Connection, params};
use crate::platform::CanonicalExt;
use crate::{
    Error, Result,
    git_run::{self, GitUse},
    local::{self, Session},
    model,
    store::{Store, one, s},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::Metadata,
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// At most this many changed files are synced before an answer.
pub const REFRESH_LIMIT: usize = 200;
/// What a refresh may take, the code graph included, before the answer
/// goes on without waiting for it.
pub const BUDGET: Duration = Duration::from_secs(2);
/// A folder whose last sync spent longer than this reading its files is
/// not refreshed before an answer (its refresh would not fit [`BUDGET`]).
pub const SLOW_SCAN: Duration = Duration::from_millis(1500);
/// A check is reused this long within one process (MCP tool calls).
pub const CACHE_TTL: Duration = Duration::from_secs(2);
/// The freshness scan stops after this many entries, or after
/// [`SCAN_TIME`], and reports the changes as unknown.
const MAX_SCAN: usize = 50_000;
const SCAN_TIME: Duration = Duration::from_secs(2);
/// `git status` is given this long.
const GIT_TIMEOUT: Duration = Duration::from_secs(5);
/// File times may lag the clock read before a scan by the kernel's tick
/// (Linux records coarse times): a file whose inode changed less than this
/// before a sync started may have changed after it, so the next check
/// compares its content with the synced one.
const MARGIN_NS: i64 = 20_000_000;
/// `graphicle sync --quiet` waits this long for another process syncing the
/// same folder before it leaves the work to that process; a foreground sync
/// waits as long before it syncs anyway ([`locked`]).
const QUIET_WAIT: Duration = Duration::from_secs(120);
/// A folder whose last sync predates the record of its sync time is
/// refreshed before an answer only up to this many synced files; a larger
/// one gets the stale note until a sync records its time.
const UNTIMED_FILES: usize = 2000;
/// Changed paths kept as examples.
const SAMPLE: usize = 10;
/// How a folder sync reads the folder's files into text, kept in its record
/// ([`Record::text`]). 1: a folder's `.html` and `.htm` files are kept as
/// they are on disk (0.1.10); syncs before it stored html2text's text of
/// them, which the first check after the upgrade finds changed.
const FOLDER_TEXT: u32 = 1;

/// `freshness` in the configuration: `auto` checks and refreshes before
/// answers, `off` never checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Auto,
    Off,
}

impl Mode {
    /// `auto` or `off`, in any case.
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "off" => Ok(Self::Off),
            _ => Err(Error::bad("freshness is auto or off")),
        }
    }
}

/// The mode in effect: `GRAPHICLE_FRESHNESS` (`auto` or `off`), else the
/// configuration's `freshness`, else `auto`.
pub fn mode(config: &model::Config) -> Mode {
    std::env::var("GRAPHICLE_FRESHNESS")
        .ok()
        .and_then(|value| Mode::parse(&value).ok())
        .or(config.freshness)
        .unwrap_or_default()
}

/// Adds the `freshness` column that holds each folder's record. Called when
/// a store opens.
pub(crate) fn migrate(db: &Connection) -> Result<()> {
    crate::store::ensure_column(db, "repo_folders", "freshness", "TEXT")
}

static BACKGROUND_BUILDS: AtomicBool = AtomicBool::new(false);

/// Lets this process start `graphicle build-graph` for a refreshed project
/// ([`crate::cli::main_with`] calls it): only the program itself, never a
/// test binary running the command line in-process.
pub fn allow_background_builds() {
    BACKGROUND_BUILDS.store(true, Ordering::Relaxed);
}

/// Undoes [`allow_background_builds`], for a server that leaves the graph jobs
/// to another process: a refreshed project's graph then waits for that one.
pub fn leave_background_builds() {
    BACKGROUND_BUILDS.store(false, Ordering::Relaxed);
}

/// What the next check compares with, taken when a sync starts reading its
/// folder ([`mark`]) and stored when it completes ([`record`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    v: u32,
    /// The snapshot the sync produced: the record holds only while the
    /// project still has it.
    snapshot: String,
    /// Wall-clock nanoseconds when the sync started reading the folder.
    since_ns: i64,
    /// The git signature then ([`git_state`]), in a git repository.
    #[serde(default)]
    git: Option<String>,
    /// How long that sync spent reading the folder.
    #[serde(default)]
    scan_ms: Option<u64>,
    /// The build whose conversions the snapshot's documents hold
    /// ([`local::converter`]); missing in records of earlier builds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    converter: Option<String>,
    /// The [`FOLDER_TEXT`] the sync read the folder's files with; 0 in
    /// records of earlier builds.
    #[serde(default)]
    text: u32,
}

/// A sync's view of its folder before it reads it. See [`mark`].
#[derive(Debug)]
pub struct Mark {
    since_ns: i64,
    git: Option<String>,
    started: Instant,
    scan_ms: Option<u64>,
}

/// The mark a folder sync takes before it reads `folder` (canonical): the
/// time, then the git signature. `store` is the data directory, left out of
/// the signature when it is inside the folder.
pub fn mark(folder: &Path, store: &Path) -> Mark {
    let since_ns = now_ns();
    let git = git_state(folder, store).map(|state| state.signature);
    Mark {
        since_ns,
        git,
        started: Instant::now(),
        scan_ms: None,
    }
}

impl Mark {
    /// The sync has read and digested its files.
    pub(crate) fn scanned(&mut self) {
        self.scan_ms = Some(self.started.elapsed().as_millis() as u64);
    }
}

/// Store `mark` as the record of `folder`'s completed sync into `snapshot`,
/// in the sync's last transaction, after the folder's alias is recorded.
pub(crate) fn record(
    db: &Connection,
    workspace: &str,
    folder: &Path,
    mark: &Mark,
    snapshot: &str,
) -> Result<()> {
    let record = Record {
        v: 1,
        snapshot: snapshot.to_string(),
        since_ns: mark.since_ns,
        git: mark.git.clone(),
        scan_ms: mark.scan_ms,
        // Every document of the snapshot was converted by this build, or
        // kept from a sync whose record named it ([`converted_here`]).
        converter: Some(local::converter()),
        text: FOLDER_TEXT,
    };
    write_record(db, workspace, folder, &record)
}

/// Whether the last completed sync of `folder` (canonical) left `snapshot`
/// with this build's document conversions ([`local::converter`]): a
/// document whose original is unchanged would convert to the text that
/// snapshot holds for it.
pub(crate) fn converted_here(
    db: &Connection,
    workspace: &str,
    folder: &Path,
    snapshot: &str,
) -> Result<bool> {
    let record: Option<String> = db
        .query_row(
            "SELECT freshness FROM repo_folders WHERE workspace_id=? AND folder_key=?",
            params![workspace, crate::folders::folder_key(folder)],
            |row| row.get(0),
        )
        .ok()
        .flatten();
    Ok(record
        .and_then(|text| serde_json::from_str::<Record>(&text).ok())
        .is_some_and(|record| {
            record.v == 1
                && !snapshot.is_empty()
                && record.snapshot == snapshot
                && record.converter.as_deref() == Some(local::converter().as_str())
        }))
}

fn write_record(db: &Connection, workspace: &str, folder: &Path, record: &Record) -> Result<()> {
    db.execute(
        "UPDATE repo_folders SET freshness=? WHERE workspace_id=? AND folder_key=?",
        params![
            serde_json::to_string(record)?,
            workspace,
            crate::folders::folder_key(folder)
        ],
    )?;
    Ok(())
}

/// Where a project stands against its folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// No folder: a conversation-only project, one created over HTTP, or a
    /// PR scratch project. Never touched.
    NotFolder,
    /// The folder it was last synced from is gone.
    Missing,
    /// Nothing changed since the last sync.
    Fresh,
    /// Files changed since the last sync.
    Changed,
}

/// A change check of one project's folder.
#[derive(Clone, Debug)]
pub struct Check {
    pub project: String,
    /// The folder checked: the one the project was last synced from.
    pub folder: Option<PathBuf>,
    pub state: State,
    /// Files changed, added or removed since the last sync (0 when fresh);
    /// `None` when the folder was too large or too slow to scan.
    pub changed: Option<usize>,
    /// Up to ten of those files, folder-relative.
    pub sample: Vec<String>,
    /// `git` when the git signature decided, `scan` when the folder was
    /// scanned, `text` when the last sync read some of the synced files
    /// otherwise than this build does (an earlier build's converted HTML),
    /// empty without a folder.
    pub method: &'static str,
    /// When the folder's last sync completed (RFC 3339).
    pub last_sync: Option<String>,
    /// What the check itself took.
    pub elapsed: Duration,
    /// How long the last sync spent reading the folder, when recorded.
    scan_ms: Option<u64>,
    /// How many files the project has from its last sync (scans only).
    files: usize,
    /// The record, when it still describes the project's snapshot.
    record: Option<Record>,
    /// The time this check's scan started and the git signature it saw.
    since_ns: i64,
    git: Option<String>,
}

impl Check {
    fn without(project: &str, state: State, folder: Option<PathBuf>) -> Self {
        Self {
            project: project.to_string(),
            folder,
            state,
            changed: None,
            sample: Vec::new(),
            method: "",
            last_sync: None,
            elapsed: Duration::ZERO,
            scan_ms: None,
            files: 0,
            record: None,
            since_ns: 0,
            git: None,
        }
    }

    /// The check as `status` shows it: `{state, folder, last_sync, changed,
    /// sample, method, seconds}`, `state` being `not_folder`, `missing`,
    /// `fresh` or `changed`.
    pub fn to_json(&self) -> Value {
        json!({
            "state": match self.state {
                State::NotFolder => "not_folder",
                State::Missing => "missing",
                State::Fresh => "fresh",
                State::Changed => "changed",
            },
            "folder": self.folder,
            "last_sync": self.last_sync,
            "changed": self.changed,
            "sample": self.sample,
            "method": self.method,
            "seconds": self.elapsed.as_secs_f64(),
        })
    }
}

/// The folder row a check reads.
struct Baseline {
    folder: PathBuf,
    synced_at: String,
    record: Option<Record>,
    snapshot: String,
    /// Files the last sync left out as binary (a `.DS_Store`, an image):
    /// rewriting them changes nothing a sync reads.
    binaries: BTreeSet<String>,
}

/// Check `project` against the folder it was last synced from. Reads only;
/// see the module documentation for how.
pub fn check(store: &Store, session: &Session, project: &str) -> Result<Check> {
    check_at(store, session, project, None)
}

/// [`check`] against `folder` (canonical), one of the project's folders,
/// instead of the one it was last synced from.
pub fn check_folder(
    store: &Store,
    session: &Session,
    project: &str,
    folder: &Path,
) -> Result<Check> {
    check_at(store, session, project, Some(folder))
}

fn check_at(
    store: &Store,
    session: &Session,
    project: &str,
    folder: Option<&Path>,
) -> Result<Check> {
    let started = Instant::now();
    let baseline = store.authorized_read(&session.workspace, &session.capability, "read", |db, p| {
        let repository = crate::store::repo(db, p, project)?;
        if crate::folders::is_pr_scratch(db, project)? {
            return Ok(None);
        }
        let row = match folder {
            Some(folder) => one(
                db,
                "SELECT path,updated_at,freshness FROM repo_folders WHERE workspace_id=? AND folder_key=? AND repository_id=? AND path IS NOT NULL",
                params![p.workspace, crate::folders::folder_key(folder), project],
            )?,
            None => one(
                db,
                "SELECT path,updated_at,freshness FROM repo_folders WHERE repository_id=? AND path IS NOT NULL ORDER BY updated_at DESC,path LIMIT 1",
                [project],
            )?,
        };
        Ok(row.map(|row| Baseline {
            folder: PathBuf::from(s(&row, "path")),
            synced_at: s(&row, "updated_at").to_string(),
            record: row["freshness"]
                .as_str()
                .and_then(|text| serde_json::from_str::<Record>(text).ok())
                .filter(|record| record.v == 1),
            snapshot: s(&repository, "snapshot").to_string(),
            binaries: repository["metadata"]["excluded"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| item["reason"] == "unsupported_binary")
                .map(|item| s(item, "path").to_string())
                .collect(),
        }))
    })?;
    let Some(baseline) = baseline else {
        return Ok(Check::without(project, State::NotFolder, None));
    };
    // The folder is the user's choice, but what lies on the way to it is
    // not: a pull can turn it, or a folder above it, into a link to another
    // machine, which `is_dir`, the scan and git would follow
    // (GHSA-g6c9-j4vm-mwq4). Checked at each check, before anything follows
    // it; a folder on a share the user chose stays allowed.
    refuse_folder_leading_away(&baseline.folder)?;
    let mut check = Check::without(project, State::Changed, Some(baseline.folder.clone()));
    check.last_sync = Some(baseline.synced_at.clone());
    check.scan_ms = baseline.record.as_ref().and_then(|record| record.scan_ms);
    if !baseline.folder.is_dir() {
        check.state = State::Missing;
        check.elapsed = started.elapsed();
        return Ok(check);
    }
    // A sync by an earlier build (no record, or one before FOLDER_TEXT)
    // stored html2text's text of the folder's HTML: those files changed,
    // whatever the folder's times or git state say.
    if baseline
        .record
        .as_ref()
        .is_none_or(|record| record.text < FOLDER_TEXT)
    {
        let (converted, files) =
            store.authorized_read(&session.workspace, &session.capability, "read", |db, _| {
                converted_html(db, project)
            })?;
        if !converted.is_empty() {
            check.method = "text";
            check.changed = Some(converted.len());
            check.sample = converted.into_iter().take(SAMPLE).collect();
            check.files = files;
            check.elapsed = started.elapsed();
            return Ok(check);
        }
    }
    let record = baseline
        .record
        .filter(|record| record.snapshot == baseline.snapshot);
    check.since_ns = now_ns();
    check.git = git_state(&baseline.folder, &store.directory).map(|state| state.signature);
    if let (Some(record), Some(now)) = (&record, &check.git)
        && record.git.as_deref() == Some(now.as_str())
    {
        check.state = State::Fresh;
        check.changed = Some(0);
        check.method = "git";
        check.record = Some(record.clone());
        check.elapsed = started.elapsed();
        return Ok(check);
    }
    // Changed since: the record's scan, else (a folder synced before
    // records existed, or a project synced from elsewhere since) the
    // folder's last completed sync.
    let since = match &record {
        Some(record) => record.since_ns,
        None => instant_ns(&baseline.synced_at).unwrap_or(0),
    };
    let heads =
        store.authorized_read(&session.workspace, &session.capability, "read", |db, _| {
            crate::store::heads(db, project)
        })?;
    check.method = "scan";
    check.record = record;
    check.files = heads.len();
    match scan(
        &baseline.folder,
        &store.directory,
        since,
        &heads,
        &baseline.binaries,
    ) {
        Some(changed) => {
            check.changed = Some(changed.len());
            check.sample = changed.iter().take(SAMPLE).cloned().collect();
            if changed.is_empty() {
                check.state = State::Fresh;
            }
        }
        None => check.changed = None,
    }
    check.elapsed = started.elapsed();
    Ok(check)
}

/// An error when the project folder `folder` now leads to another machine
/// through a symbolic link on the way
/// ([`graphicle::path_guard::chosen_folder_leads_away`]).
fn refuse_folder_leading_away(folder: &Path) -> Result<()> {
    if graphicle::path_guard::chosen_folder_leads_away(folder) {
        return Err(Error::bad(format!(
            "{} leads to another machine through a symbolic link; it is not checked or synced",
            folder.display()
        )));
    }
    Ok(())
}

/// The project's `.html` and `.htm` heads that hold converted text (an
/// `am_binary_heads` row names their original), and, when there are some,
/// how many heads it has.
fn converted_html(db: &Connection, project: &str) -> Result<(Vec<String>, usize)> {
    let mut statement = db.prepare(
        "SELECT b.path FROM am_binary_heads b JOIN repo_heads h ON h.repository_id=b.repository_id AND h.path=b.path AND h.sha256=b.source_sha WHERE b.repository_id=? ORDER BY b.path",
    )?;
    let html: Vec<String> = statement
        .query_map([project], |row| row.get::<_, String>(0))?
        .collect::<crate::db::Result<Vec<String>>>()?
        .into_iter()
        .filter(|path| crate::documents::html(path))
        .collect();
    if html.is_empty() {
        return Ok((html, 0));
    }
    let files: i64 = db.query_row(
        "SELECT count(*) FROM repo_heads WHERE repository_id=?",
        [project],
        |row| row.get(0),
    )?;
    Ok((html, files as usize))
}

/// The files under `folder` (the sync's walk, [`local::folder_entries`]) whose inode changed after
/// `since_ns`, and the synced files (`heads`, path to SHA-256) that are gone;
/// `None` when the folder holds more than [`MAX_SCAN`] entries or the scan
/// takes longer than [`SCAN_TIME`]. A file whose inode changed within
/// [`MARGIN_NS`] before `since_ns` counts when its content differs from the
/// synced one. Files the sync never reads (symlinks, credentials, and the
/// `binaries` it left out last time) count only when they replaced a synced
/// file; the data directory, when it is inside the folder, never counts.
fn scan(
    folder: &Path,
    store: &Path,
    since_ns: i64,
    heads: &BTreeMap<String, String>,
    binaries: &BTreeSet<String>,
) -> Option<BTreeSet<String>> {
    let started = Instant::now();
    let store = store.canonical().ok();
    let inside = store
        .as_deref()
        .and_then(|dir| dir.strip_prefix(folder).ok());
    let threshold = since_ns.saturating_sub(MARGIN_NS);
    let mut seen = BTreeSet::new();
    let mut changed = BTreeSet::new();
    // A walk that cannot start ([`local::folder_walk`]) tells nothing: the
    // check cannot say, and a sync reports why.
    if local::folder_walk(folder).is_err() {
        return None;
    }
    for (count, entry) in local::folder_entries(folder).enumerate() {
        if count > MAX_SCAN || started.elapsed() > SCAN_TIME {
            return None;
        }
        // An unreadable entry fails the sync itself; a check passes over it.
        let Ok(entry) = entry else { continue };
        let Some(kind) = entry.file_type() else {
            continue;
        };
        // The folder itself or a directory; a tracked file the walk left
        // out comes at depth 0 too, and is scanned.
        if entry.path() == folder || kind.is_dir() {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(folder) else {
            continue;
        };
        if inside.is_some_and(|inside| relative.starts_with(inside)) {
            continue;
        }
        let relative = relative.to_string_lossy().replace('\\', "/");
        let name = entry.file_name().to_str().unwrap_or("");
        let read = !kind.is_symlink() && !local::sensitive(name) && !binaries.contains(&relative);
        // A synced file the sync no longer reads counts as changed as it
        // is: its content is never read here (a link is not followed).
        if !read && heads.contains_key(&relative) {
            changed.insert(relative.clone());
        } else if read {
            let newer = match std::fs::symlink_metadata(entry.path()) {
                Ok(meta) => {
                    let at = changed_ns(&meta);
                    at > since_ns
                        || (at > threshold
                            && !same_content(folder, &relative, name, heads.get(&relative)))
                }
                Err(_) => true,
            };
            if newer {
                changed.insert(relative.clone());
            }
        }
        seen.insert(relative);
    }
    for head in heads.keys() {
        if !seen.contains(head) && !inside.is_some_and(|inside| Path::new(head).starts_with(inside))
        {
            changed.insert(head.clone());
        }
    }
    Some(changed)
}

/// Whether the file `relative` under `folder` reads, as a sync reads it
/// ([`local::sync_view`]: Graphicle's own lines and files left out), as
/// what was synced as `head` (its SHA-256), or is left out and was never
/// synced. A document (whose synced text is extracted), a file over the
/// sync's limit and an unreadable file never do.
fn same_content(folder: &Path, relative: &str, name: &str, head: Option<&String>) -> bool {
    if crate::documents::converted_in_folder(name) {
        return false;
    }
    match (local::sync_view(folder, relative), head) {
        (Some(None), None) => true,
        (Some(Some(text)), Some(head)) => graphicle_memory::text::sha256(text.as_bytes()) == *head,
        _ => false,
    }
}

/// One entry of `git ls-files --stage -z` in a folder: whether it is a
/// gitlink (a submodule), and its name relative to the folder.
struct Staged {
    gitlink: bool,
    name: PathBuf,
}

/// The index entries under `folder`, or `None` when git cannot list them or
/// any name is not plain ([`plain_name`]): `git status` lstats every entry
/// it lists, and on Windows an entry named `\\host\share\x` (a crafted
/// `.git/index`) would reach that host (GHSA-g6c9-j4vm-mwq4). The same
/// listing names the submodules.
fn staged_entries(folder: &Path) -> Option<Vec<Staged>> {
    parse_staged(&git(folder, &["ls-files", "--stage", "-z", "--", "."])?)
}

/// [`staged_entries`] of `folder`, a folder in the work tree whose top is
/// `root`. git looks a folder up in the whole index when it lists a
/// subfolder's untracked files, so for a subfolder the whole index is read
/// and its order checked ([`parse_staged`]); the entries under `folder`
/// are kept, named relative to it.
fn staged_entries_in(folder: &Path, root: &Path) -> Option<Vec<Staged>> {
    let prefix = folder.strip_prefix(root).ok()?;
    if prefix.as_os_str().is_empty() {
        return staged_entries(folder);
    }
    let all = parse_staged(&git(root, &["ls-files", "--stage", "-z"])?)?;
    // On Windows and macOS git may match the folder to index names that
    // differ from it only in ASCII case: such names are not listed here, so
    // the check scans instead.
    let fold = |path: &Path| PathBuf::from(path.to_string_lossy().to_ascii_lowercase());
    let folded_prefix = fold(prefix);
    let mut inside = Vec::new();
    for entry in all {
        // The folder is itself an index entry, or lies inside a gitlink (an
        // unpopulated submodule): git lists nothing inside it, so the check
        // scans.
        if entry.gitlink && prefix.starts_with(&entry.name) {
            return None;
        }
        match entry.name.strip_prefix(prefix) {
            Ok(name) if name.as_os_str().is_empty() => return None,
            Ok(name) => inside.push(Staged {
                gitlink: entry.gitlink,
                name: name.to_path_buf(),
            }),
            Err(_)
                if cfg!(any(windows, target_os = "macos"))
                    && fold(&entry.name).starts_with(&folded_prefix) =>
            {
                return None;
            }
            Err(_) => {}
        }
    }
    Some(inside)
}

/// [`staged_entries`]' reading of git's output. git keeps the index sorted
/// by name, byte by byte, and looks a folder up in it by binary search when
/// it lists untracked files: in a crafted index out of that order git would
/// miss a tracked folder and look into it as an untracked one (reading a
/// nested `.git` there) where this check takes it as tracked. Such an
/// index is refused.
fn parse_staged(output: &[u8]) -> Option<Vec<Staged>> {
    let mut previous: &[u8] = &[];
    output
        .split(|b| *b == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let at = entry.iter().position(|b| *b == b'\t')?;
            let name = &entry[at + 1..];
            // git compares index names byte by byte, `/` included, so an
            // empty, `.` or `..` part (which `Path` drops or keeps apart)
            // would make a folder here that git does not see.
            if name < previous
                || name
                    .split(|b| *b == b'/')
                    .any(|part| part.is_empty() || part == b"." || part == b"..")
            {
                return None;
            }
            previous = name;
            #[cfg(unix)]
            let name = {
                use std::os::unix::ffi::OsStrExt;
                std::ffi::OsStr::from_bytes(name).to_os_string()
            };
            #[cfg(not(unix))]
            let name = std::ffi::OsString::from(std::str::from_utf8(name).ok()?);
            plain_name(&name).then(|| Staged {
                gitlink: entry.starts_with(b"160000 "),
                name: PathBuf::from(name),
            })
        })
        .collect()
}

/// Whether `name` is a plain relative name: one or more ordinary parts, no
/// root, prefix, `.` or `..`, and on Windows no `\` or `:`. Only such a name
/// is joined to a folder: on Windows `\\host\share\x` or `C:x` would replace
/// it.
fn plain_name(name: &std::ffi::OsStr) -> bool {
    // On Windows a part ending in a dot or a space names another file
    // without the verbatim prefix (`sub.` is `sub`) than with it.
    let windows_trimmed =
        |part: &std::ffi::OsStr| cfg!(windows) && part.to_string_lossy().ends_with(['.', ' ']);
    !name.is_empty()
        && (!cfg!(windows) || !name.to_string_lossy().contains(['\\', ':']))
        && Path::new(name).components().all(
            |part| matches!(part, std::path::Component::Normal(part) if !windows_trimmed(part)),
        )
}

/// `folder` with the plain relative name `relative` added part by part, so
/// a `/` in it never stays in a Windows verbatim (`\\?\`) path as a literal
/// character.
fn join_parts(folder: &Path, relative: &Path) -> PathBuf {
    let mut path = folder.to_path_buf();
    for part in relative.components() {
        path.push(part.as_os_str());
    }
    path
}

/// Whether every submodule recorded under `folder` (its index entries
/// `staged`) keeps git local: `git status` reads each one's own `.git`
/// (GHSA-g6c9-j4vm-mwq4), so a submodule whose `.git` file or folder leads
/// to another machine stops the check, which then scans instead. `git
/// status` goes on into a checked-out submodule (its index, its untracked
/// folders and its own submodules), so those are checked too, to a depth
/// of 8.
fn submodules_are_local(folder: &Path, staged: &[Staged]) -> bool {
    submodules_are_local_at(folder, staged, 0, &mut Visits::default())
}

/// Submodules counted in one check: every gitlink (at most 1024, counted
/// before it is checked, so a crafted index cannot make the work grow), and
/// the checked-out ones looked into (at most 256).
#[derive(Default)]
struct Visits {
    gitlinks: usize,
    checked_out: usize,
}

fn submodules_are_local_at(
    folder: &Path,
    staged: &[Staged],
    depth: usize,
    visits: &mut Visits,
) -> bool {
    if depth > 8 {
        return false;
    }
    staged.iter().filter(|entry| entry.gitlink).all(|entry| {
        visits.gitlinks += 1;
        if visits.gitlinks > 1024 {
            return false;
        }
        let submodule = join_parts(folder, &entry.name);
        // `git_dir_is_local` climbs from where a link at the submodule path
        // leads as well as from the path as spelled.
        if graphicle::path_guard::link_points_remote(&submodule)
            || !graphicle::path_guard::git_dir_is_local(&submodule)
        {
            return false;
        }
        // Git for Windows takes a junction for a folder and goes on into
        // it, which std reports as a link: a gitlink path that is a link
        // there makes the check scan.
        if cfg!(windows) && submodule.is_symlink() {
            return false;
        }
        // Checked out (a real folder, as git requires, holding `.git`):
        // git looks into it.
        let checked_out = submodule.symlink_metadata().is_ok_and(|meta| meta.is_dir())
            && submodule.join(".git").symlink_metadata().is_ok();
        if !checked_out {
            return true;
        }
        visits.checked_out += 1;
        if visits.checked_out > 256 || !work_tree_is(&submodule, &submodule) {
            return false;
        }
        let Some(inner) = staged_entries(&submodule) else {
            return false;
        };
        untracked_repos_are_local(&submodule, &inner)
            && submodules_are_local_at(&submodule, &inner, depth + 1, visits)
    })
}

/// The files git reads from the work tree's folders as it lists them:
/// ignore rules, attributes, and the submodules' settings.
const IN_TREE_GIT_FILES: [&str; 3] = [".gitignore", ".gitattributes", ".gitmodules"];

/// Rounds of `git check-ignore`, at most, in one [`untracked_repos_are_local`].
const UNTRACKED_ROUNDS: usize = 16;

/// Whether no folder that `git status` looks into for untracked files under
/// `folder` (index entries `staged`) holds a `.git` that leads to another
/// machine. git checks each untracked folder for a nested repository (it
/// reads the folder's `.git` file and looks at the git folder it names)
/// before it decides to list or enter it, and goes on into untracked folders
/// that are not ignored. The same folders are visited here: the folders of
/// tracked files are listed, each other folder found has its `.git` checked
/// ([`graphicle::path_guard::git_dir_is_local`]), and those that `git
/// check-ignore` does not ignore are entered in turn. Links are not entered
/// (git does not follow them). Past [`MAX_SCAN`] entries or
/// [`UNTRACKED_ROUNDS`] rounds the answer is false and the check scans.
fn untracked_repos_are_local(folder: &Path, staged: &[Staged]) -> bool {
    // On Windows and macOS git matches index names to folders without
    // regard to ASCII case when `core.ignorecase` is set (its default
    // there), with case when it is not: `sub` on disk is the tracked `Sub`
    // in one reading only. A folder whose case differs from the index
    // makes the check scan.
    fn key(path: &Path) -> PathBuf {
        PathBuf::from(path.to_string_lossy().to_ascii_lowercase())
    }
    let folds = cfg!(any(windows, target_os = "macos"));
    let mut tracked = HashSet::new();
    let mut gitlinks = HashSet::new();
    let mut files = HashSet::new();
    for entry in staged {
        if entry.gitlink {
            gitlinks.insert(entry.name.clone());
        } else {
            files.insert(entry.name.clone());
        }
        tracked.extend(entry.name.ancestors().skip(1).map(Path::to_path_buf));
    }
    // A gitlink that is also a file or a folder of tracked files (an
    // unmerged index, or a crafted one): git may take the folder for
    // either, so the check scans.
    if gitlinks
        .iter()
        .any(|link| tracked.contains(link) || files.contains(link))
    {
        return false;
    }
    let (folded_tracked, folded_gitlinks): (HashSet<PathBuf>, HashSet<PathBuf>) = if folds {
        (
            tracked.iter().map(|path| key(path)).collect(),
            gitlinks.iter().map(|path| key(path)).collect(),
        )
    } else {
        Default::default()
    };
    // The same collision without regard to case, where git may fold it.
    if folds {
        let folded_files: HashSet<PathBuf> = files.iter().map(|path| key(path)).collect();
        if folded_gitlinks
            .iter()
            .any(|link| folded_tracked.contains(link) || folded_files.contains(link))
        {
            return false;
        }
    }
    let mut listed = 0usize;
    // The folders below `relative` (none for a folder that cannot be read,
    // as git passes over it), `None` past the entry limit.
    let mut folders_in = |relative: &Path| -> Option<Vec<PathBuf>> {
        let mut found = Vec::new();
        let Ok(entries) = std::fs::read_dir(join_parts(folder, relative)) else {
            return Some(found);
        };
        for entry in entries.flatten() {
            listed += 1;
            if listed > MAX_SCAN {
                return None;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            // git reads these files in every folder it lists (by name, so
            // on a file system that ignores case `.GITIGNORE` is read for
            // `.gitignore`); one that is a link to another machine makes the
            // check scan.
            if kind.is_symlink()
                && IN_TREE_GIT_FILES
                    .iter()
                    .any(|name| entry.file_name().eq_ignore_ascii_case(name))
                && graphicle::path_guard::link_points_remote(&entry.path())
            {
                return None;
            }
            if kind.is_dir() && entry.file_name() != ".git" {
                found.push(relative.join(entry.file_name()));
            }
        }
        Some(found)
    };
    // Tracked folders, entered without a nested-repository check.
    let mut queue = vec![PathBuf::new()];
    let mut untracked = Vec::new();
    while let Some(relative) = queue.pop() {
        let Some(children) = folders_in(&relative) else {
            return false;
        };
        for child in children {
            if gitlinks.contains(&child) {
                continue;
            }
            if tracked.contains(&child) {
                queue.push(child);
                continue;
            }
            let folded = folds.then(|| key(&child));
            if folded.is_some_and(|folded| {
                folded_gitlinks.contains(&folded) || folded_tracked.contains(&folded)
            }) {
                return false;
            }
            untracked.push(child);
        }
    }
    let mut rounds = 0;
    while !untracked.is_empty() {
        rounds += 1;
        if rounds > UNTRACKED_ROUNDS {
            return false;
        }
        for relative in &untracked {
            let path = join_parts(folder, relative);
            if path.join(".git").symlink_metadata().is_ok()
                && !graphicle::path_guard::git_dir_is_local(&path)
            {
                return false;
            }
        }
        let Some(ignored) = ignored_among(folder, &untracked) else {
            return false;
        };
        let mut next = Vec::new();
        for relative in untracked
            .iter()
            .filter(|relative| !ignored.contains(*relative))
        {
            let Some(children) = folders_in(relative) else {
                return false;
            };
            next.extend(children);
        }
        untracked = next;
    }
    true
}

/// The folders among `relative` (under `folder`) that git ignores, as `git
/// check-ignore` reports them; `None` when git fails.
fn ignored_among(folder: &Path, relative: &[PathBuf]) -> Option<HashSet<PathBuf>> {
    let mut input = Vec::new();
    for path in relative {
        // git's own names use `/` on every platform.
        let text = path.to_string_lossy();
        let text = if cfg!(windows) {
            text.replace('\\', "/")
        } else {
            text.into_owned()
        };
        // A name with a NUL byte cannot be passed, and one starting with
        // `:` would be read as pathspec magic (which `check-ignore` does not
        // let `GIT_LITERAL_PATHSPECS` turn off): the check scans instead.
        if text.contains('\0') || text.starts_with(':') {
            return None;
        }
        input.extend_from_slice(text.as_bytes());
        input.push(0);
    }
    let mut command = git_command(folder, &["check-ignore", "-z", "--stdin"])?;
    let (status, output) = run_bounded(&mut command, Some(input), GIT_TIMEOUT)?;
    // 0: some are ignored; 1: none is.
    match status.code() {
        Some(0) => Some(
            output
                .split(|b| *b == 0)
                .filter(|name| !name.is_empty())
                .map(|name| {
                    let name = String::from_utf8_lossy(name);
                    PathBuf::from(if cfg!(windows) {
                        name.replace('/', "\\")
                    } else {
                        name.into_owned()
                    })
                })
                .collect(),
        ),
        Some(1) => Some(HashSet::new()),
        _ => None,
    }
}

/// Whether git, run in `folder`, takes `root` for the top of its work tree.
/// A work tree moved elsewhere (`core.worktree`), or a `.git` folder git
/// passes over, would list names relative to another folder, so a caller
/// scans instead when this is false.
fn work_tree_is(folder: &Path, root: &Path) -> bool {
    let Some(out) = git(folder, &["rev-parse", "--show-toplevel"]) else {
        return false;
    };
    // git ends the path with one line ending; any other text is not taken.
    let Some(top) = std::str::from_utf8(&out)
        .ok()
        .and_then(|out| out.strip_suffix('\n'))
    else {
        return false;
    };
    #[cfg(windows)]
    let top = top.strip_suffix('\r').unwrap_or(top);
    let top = Path::new(top);
    // A top on another machine is not looked at, unless it is on the share
    // the folder itself is on (GHSA-g6c9-j4vm-mwq4).
    let home = graphicle::path_guard::share_home(root);
    if graphicle::path_guard::leaves_share(home.as_deref(), top)
        || graphicle::path_guard::chosen_folder_leads_away(top)
    {
        return false;
    }
    // git prints the real path (on Windows with long names and the case on
    // disk), so both sides are compared in that form.
    matches!((root.canonical(), top.canonical()), (Ok(here), Ok(there)) if here == there)
}

/// A folder's git state.
struct GitState {
    signature: String,
}

/// The git signature of `folder` (canonical): its commit, and each entry of
/// `git status --porcelain=v2` inside the folder with the listed file's size,
/// times and inode (a nested repository's or a submodule's files one by
/// one), leaving out what the sync never reads and the data directory
/// `store`. `None` outside a git repository, in a folder the repository
/// ignores (git lists none of its files, the sync reads them all), or when
/// git is missing, fails or takes longer than five seconds: the check then
/// scans.
fn git_state(folder: &Path, store: &Path) -> Option<GitState> {
    // Link checks below see links made since the last check.
    graphicle::path_guard::forget_link_checks();
    // `symlink_metadata`, not `exists`: a `.git` link is not followed before
    // `git` checks where it leads (GHSA-g6c9-j4vm-mwq4).
    let root = folder
        .ancestors()
        .find(|ancestor| ancestor.join(".git").symlink_metadata().is_ok())?;
    // A `.git` link that leads to another machine, or nowhere, is not a
    // repository root to trust: the check scans instead.
    let dot_git = root.join(".git");
    if graphicle::path_guard::link_points_remote(&dot_git) || !dot_git.exists() {
        return None;
    }
    let prefix = folder
        .strip_prefix(root)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    // Paths are checked under `root`, so git must work in that same tree
    // before it lists submodules or reads status there.
    if !work_tree_is(folder, root) {
        return None;
    }
    // git reads the ignore rules and attributes of each folder from the top
    // of the work tree down to `folder`, and the top's `.gitmodules`: one
    // that is a link to another machine makes the check scan (the folders
    // below are checked as they are listed).
    for dir in folder.ancestors() {
        if IN_TREE_GIT_FILES
            .iter()
            .any(|name| graphicle::path_guard::link_points_remote(&dir.join(name)))
        {
            return None;
        }
        if dir == root {
            break;
        }
    }
    // Every name in the index is plain, every submodule keeps git local,
    // and no untracked folder git looks into leads it elsewhere.
    let staged = staged_entries_in(folder, root)?;
    if !submodules_are_local(folder, &staged) || !untracked_repos_are_local(folder, &staged) {
        return None;
    }
    let output = git(
        folder,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--untracked-files=all",
            "--ignored=matching",
            "--no-renames",
            "--ignore-submodules=none",
            "--",
            ".",
        ],
    )?;
    let (head, entries, ignored) = porcelain(&output, &prefix);
    if ignored {
        return None;
    }
    let inside = store
        .canonical()
        .ok()
        .and_then(|dir| dir.strip_prefix(folder).ok().map(Path::to_path_buf));
    let mut digest = Sha256::new();
    digest.update(head.as_bytes());
    digest.update([0]);
    let mut listed = 0usize;
    for (relative, record) in &entries {
        if inside
            .as_deref()
            .is_some_and(|inside| Path::new(relative).starts_with(inside))
        {
            continue;
        }
        digest.update(record);
        digest.update([0]);
        // Only plain relative names are joined: on Windows a listed name such
        // as `\\host\share\x` or `C:x` would replace the folder
        // (GHSA-g6c9-j4vm-mwq4). Such a listing makes the check scan.
        if !plain_name(std::ffi::OsStr::new(relative)) {
            return None;
        }
        let path = join_parts(folder, Path::new(relative));
        // `symlink_metadata` follows links on the way to the last part.
        if !graphicle::path_guard::may_follow(&path) {
            return None;
        }
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => {
                // A nested repository or a submodule: git lists the folder,
                // the sync reads its files.
                // A walk that cannot start ([`local::folder_walk`]) makes
                // the check scan.
                let walk = local::folder_walk(&path).ok()?;
                for entry in walk.build().flatten() {
                    listed += 1;
                    if listed > MAX_SCAN {
                        return None;
                    }
                    if entry.file_type().is_some_and(|kind| !kind.is_dir())
                        && let Ok(meta) = std::fs::symlink_metadata(entry.path())
                    {
                        digest.update(entry.path().to_string_lossy().as_bytes());
                        digest.update(stat(&meta).as_bytes());
                    }
                }
            }
            Ok(meta) => digest.update(stat(&meta).as_bytes()),
            Err(_) => digest.update(b"-"),
        }
        digest.update([0]);
    }
    Some(GitState {
        signature: format!("{:x}", digest.finalize()),
    })
}

/// The commit and the entries of `git status --porcelain=v2 -z --branch
/// --ignored=matching` output, as (folder-relative path, record), and whether
/// the repository ignores the folder itself or a folder above it. Paths in
/// the output are relative to the repository; `prefix` is the folder's own
/// path in it ("" at its top level). Entries outside the folder, ignored
/// entries (the sync reads the same ignore files) and names the sync never
/// reads are left out.
fn porcelain(output: &[u8], prefix: &str) -> (String, Vec<(String, Vec<u8>)>, bool) {
    let mut head = String::new();
    let mut entries = Vec::new();
    let mut ignored = false;
    let mut records = output.split(|byte| *byte == 0);
    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        if let Some(oid) = record.strip_prefix(b"# branch.oid ") {
            head = String::from_utf8_lossy(oid).into_owned();
            continue;
        }
        // Ordinary (1), renamed (2: the original path follows as a record
        // of its own), unmerged (u), untracked (?) and ignored (!) entries.
        let fields = match record[0] {
            b'1' => 9,
            b'2' => 10,
            b'u' => 11,
            b'?' | b'!' => 2,
            _ => continue,
        };
        if record[0] == b'2' {
            records.next();
        }
        let Some(path) = record.splitn(fields, |byte| *byte == b' ').nth(fields - 1) else {
            continue;
        };
        let path = String::from_utf8_lossy(path);
        if record[0] == b'!' {
            let path = path.trim_end_matches('/');
            ignored |= !prefix.is_empty()
                && (prefix == path
                    || prefix
                        .strip_prefix(path)
                        .is_some_and(|rest| rest.starts_with('/')));
            continue;
        }
        let relative = if prefix.is_empty() {
            path.as_ref()
        } else {
            match path
                .strip_prefix(prefix)
                .and_then(|rest| rest.strip_prefix('/'))
            {
                Some(rest) => rest,
                None => continue,
            }
        }
        .trim_end_matches('/');
        if relative.is_empty()
            || relative
                .split('/')
                .any(|part| local::SKIPPED_NAMES.contains(&part))
            || local::skipped_file(relative)
        {
            continue;
        }
        entries.push((relative.to_string(), record.to_vec()));
    }
    (head, entries, ignored)
}

/// Run git in `folder` and return its standard output, or `None` when it
/// cannot start, fails or runs past [`GIT_TIMEOUT`] (it is then killed). The
/// variables a git hook sets are removed, so git finds the folder's own
/// repository, and optional locks are off, so the check never writes the
/// index another git process may be using.
pub(crate) fn git(folder: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut command = git_command(folder, args)?;
    let (status, output) = run_bounded(&mut command, None, GIT_TIMEOUT)?;
    status.success().then_some(output)
}

/// The git command [`git`] runs, or `None` in a checkout where git is not
/// started ([`git_run::Git::open`]): the caller then goes on without git.
fn git_command(folder: &Path, args: &[&str]) -> Option<std::process::Command> {
    let mut command = git_run::Git::open(folder, GitUse::Read).ok()?.command();
    command
        .args(args)
        .env("LC_ALL", "C")
        .stderr(std::process::Stdio::null());
    Some(command)
}

/// Start `command`, give it `input` on its standard input (else none), and
/// return its exit status and standard output; `None` when it cannot start
/// or runs past `timeout`. A command that runs past it is killed, on every
/// platform, and then waited for. The child is waited for on this thread
/// only, after any kill, so its process id stays its own until then.
fn run_bounded(
    command: &mut std::process::Command,
    input: Option<Vec<u8>>,
    timeout: Duration,
) -> Option<(std::process::ExitStatus, Vec<u8>)> {
    use std::io::{Read, Write};
    use std::process::Stdio;
    let deadline = Instant::now() + timeout;
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped());
    let mut child = command.spawn().ok()?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let output = child.stdout.take().and_then(|mut stdout| {
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut output = Vec::new();
            let _ = send.send(stdout.read_to_end(&mut output).map(|_| output));
        });
        receive.recv_timeout(timeout).ok()?.ok()
    });
    // Its output has ended: the child is about to exit, or has.
    let status = output.as_ref().and_then(|_| {
        loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                _ => break None,
            }
        }
    });
    match (status, output) {
        (Some(status), Some(output)) => Some((status, output)),
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            None
        }
    }
}

/// Size, modification and change times and inode, as the signature reads
/// them.
fn stat(meta: &Metadata) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        format!(
            "{}:{}.{}:{}.{}:{}",
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec(),
            meta.ino()
        )
    }
    #[cfg(not(unix))]
    {
        format!("{}:{}", meta.len(), changed_ns(meta))
    }
}

/// When the file's inode last changed, in nanoseconds: every write moves
/// it, and unlike the modification time no tool can set it back.
fn changed_ns(meta: &Metadata) -> i64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.ctime()
            .saturating_mul(1_000_000_000)
            .saturating_add(meta.ctime_nsec())
    }
    #[cfg(not(unix))]
    {
        meta.modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(i64::MAX, |since| since.as_nanos() as i64)
    }
}

fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos() as i64)
}

/// An RFC 3339 instant in nanoseconds since the epoch.
fn instant_ns(value: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()?
        .timestamp_nanos_opt()
}

/// What [`ensure`] does with a refreshed project's code graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphPolicy {
    /// Build it in a `graphicle build-graph` process (as `sync
    /// --background` does) and wait for it within [`BUDGET`]; past that the
    /// answer reads the latest code graph with the changed files withheld
    /// (the lag fallback) while the process finishes.
    Wait,
    /// The caller builds it (`ask` builds a waiting graph before it answers).
    Skip,
}

/// How [`ensure`] runs.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub mode: Mode,
    pub graph: GraphPolicy,
}

impl Options {
    /// `context`, `status` and MCP tool calls.
    pub fn answer(config: &model::Config) -> Self {
        Self {
            mode: mode(config),
            graph: GraphPolicy::Wait,
        }
    }
    /// `ask`, which builds the code graph itself.
    pub fn ask(config: &model::Config) -> Self {
        Self {
            mode: mode(config),
            graph: GraphPolicy::Skip,
        }
    }
}

/// The key of the object [`Outcome::attach`] adds to a reply.
pub const KEY: &str = "folder_freshness";

/// What [`ensure`] did, for the answer: nothing to report, or a
/// `folder_freshness` object with a note.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    report: Option<Value>,
}

impl Outcome {
    /// The `folder_freshness` object: `{status: "refreshed", changed, seconds,
    /// graph, note}` or `{status: "stale", changed, reason, note}` (with
    /// `error` when the refresh failed). `None` when there is nothing to
    /// report: the project is fresh, has no folder, or freshness is off.
    pub fn report(&self) -> Option<&Value> {
        self.report.as_ref()
    }
    /// The note, for a person: what was synced, or what is stale and the
    /// command that syncs it.
    pub fn note(&self) -> Option<&str> {
        self.report.as_ref()?.get("note")?.as_str()
    }
    /// Whether the data is stale.
    pub fn stale(&self) -> bool {
        self.report
            .as_ref()
            .is_some_and(|report| report["status"] == "stale")
    }
    /// Add the `folder_freshness` object to a JSON reply that is an object.
    pub fn attach(&self, value: &mut Value) {
        if let (Some(report), Some(object)) = (&self.report, value.as_object_mut()) {
            object.insert(KEY.into(), report.clone());
        }
    }
    /// Add the `folder_freshness` object to an MCP `tools/call` reply: into its
    /// structured content and into the JSON text the agent reads, else as a
    /// text item of its own. Error replies are left as they are.
    pub fn attach_mcp(&self, reply: &mut Value) {
        let Some(report) = &self.report else { return };
        let Some(result) = reply.get_mut("result").and_then(Value::as_object_mut) else {
            return;
        };
        if result.get("isError") == Some(&Value::Bool(true)) {
            return;
        }
        if let Some(structured) = result
            .get_mut("structuredContent")
            .and_then(Value::as_object_mut)
        {
            structured.insert(KEY.into(), report.clone());
        }
        let Some(content) = result.get_mut("content").and_then(Value::as_array_mut) else {
            return;
        };
        let annotated = content.first_mut().is_some_and(|first| {
            let parsed = first["text"]
                .as_str()
                .and_then(|text| serde_json::from_str::<Value>(text).ok());
            match parsed {
                Some(Value::Object(mut object)) => {
                    object.insert(KEY.into(), report.clone());
                    first["text"] = json!(Value::Object(object).to_string());
                    true
                }
                _ => false,
            }
        });
        if !annotated && let Some(note) = report["note"].as_str() {
            content.push(json!({"type":"text","text":format!("graphicle: {note}")}));
        }
    }
    /// Print the note on standard error when it is a terminal.
    pub fn tell(&self) {
        use std::io::IsTerminal;
        if let Some(note) = self.note()
            && std::io::stderr().is_terminal()
        {
            eprintln!("graphicle: {note}");
        }
    }
}

/// Checks reused within [`CACHE_TTL`], by data directory and project: the
/// stale outcome again, or nothing to report (fresh, or refreshed then).
static RECENT: Mutex<Option<Recent>> = Mutex::new(None);
type Recent = HashMap<(PathBuf, String), (Instant, Outcome)>;

/// Before an answer from `project`: check its folder and, within
/// [`REFRESH_LIMIT`] changed files and a quick sync, sync them (the code
/// graph as `options.graph` says); otherwise report the data as stale. Never
/// fails: an error is reported in the outcome, and a check that cannot run
/// reports nothing. Two processes never refresh one folder at once: the
/// second waits up to [`BUDGET`] for the first, then checks again.
pub fn ensure(store: &Store, session: &Session, project: &str, options: Options) -> Outcome {
    if options.mode == Mode::Off {
        return Outcome::default();
    }
    // Read-only mode syncs nothing and takes no lock file: the answer says
    // the folder's changes, if any, were not brought in.
    if crate::db::read_only() {
        let mut check = Check::without(project, State::Changed, None);
        check.changed = None;
        return stale(
            &check,
            "read_only",
            Some("the data folder is open read-only; changes were not synced".into()),
        );
    }
    let key = (store.directory.to_path_buf(), project.to_string());
    {
        let mut recent = RECENT.lock().unwrap_or_else(PoisonError::into_inner);
        let recent = recent.get_or_insert_with(HashMap::new);
        recent.retain(|_, (at, _)| at.elapsed() < CACHE_TTL);
        if let Some((_, outcome)) = recent.get(&key) {
            return outcome.clone();
        }
    }
    // A check or lock that fails is reported, never passed off as fresh.
    let outcome = refresh(store, session, project, options).unwrap_or_else(|error| {
        let mut check = Check::without(project, State::Changed, None);
        check.changed = None;
        stale(&check, "error", Some(error.message))
    });
    let kept = if outcome.stale() {
        outcome.clone()
    } else {
        Outcome::default()
    };
    RECENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(HashMap::new)
        .insert(key, (Instant::now(), kept));
    outcome
}

fn refresh(store: &Store, session: &Session, project: &str, options: Options) -> Result<Outcome> {
    let started = Instant::now();
    let first = check(store, session, project)?;
    let Some(folder) = refreshable(&first) else {
        if first.state == State::Fresh {
            upgrade_index(store, project);
        }
        return Ok(Outcome::default());
    };
    if let Some(stale) = too_much(&first) {
        return Ok(stale);
    }
    let Some(lock) = lock(&store.directory, &folder, BUDGET)? else {
        return Ok(stale(&first, "busy", None));
    };
    // Another process may have synced the folder while this one waited.
    let check = check(store, session, project)?;
    if refreshable(&check).as_deref() != Some(folder.as_path()) {
        return Ok(Outcome::default());
    }
    if let Some(stale) = too_much(&check) {
        return Ok(stale);
    }
    let synced = match local::sync_folder_for_answer(store, session, &folder, Some(project)) {
        Ok(synced) => synced,
        Err(error) => return Ok(stale(&check, "error", Some(error.message))),
    };
    drop(lock);
    // Nothing differed after all (a file touched, or written just before
    // the last sync): the record moved on, and there is nothing to report.
    if synced["replayed"] == true {
        return Ok(Outcome::default());
    }
    let graph = match options.graph {
        GraphPolicy::Skip => "skipped",
        GraphPolicy::Wait => graph_within(
            store,
            session,
            project,
            BUDGET.saturating_sub(started.elapsed()),
        ),
    };
    let changed = check.changed.unwrap_or(0);
    let seconds = started.elapsed().as_secs_f64();
    let mut note = format!(
        "synced {changed} changed {} before answering ({seconds:.1} s)",
        files(changed)
    );
    if graph == "background" {
        note.push_str("; the code graph is being rebuilt in the background");
    }
    Ok(Outcome {
        report: Some(
            json!({"status":"refreshed","changed":changed,"seconds":seconds,
            "graph":graph,"sample":check.sample,"note":note}),
        ),
    })
}

/// Bring a passage index an older program built to this program's format,
/// for a project whose files have not changed since: no sync would. Once; an
/// error leaves the index as it was, and questions read the files themselves.
fn upgrade_index(store: &Store, project: &str) {
    if let Ok(true) = store.read(|db| crate::passage_index::upgradable(db, project)) {
        let _ = crate::passage_index::update(store, project, false);
    }
}

/// The folder to refresh when `check` found changes.
fn refreshable(check: &Check) -> Option<PathBuf> {
    (check.state == State::Changed)
        .then(|| check.folder.clone())
        .flatten()
}

/// The stale outcome when a refresh would not fit: too many changes, a
/// folder too large to count them, or a slow sync (a sync whose time was
/// never recorded counts as slow on a large folder).
fn too_much(check: &Check) -> Option<Outcome> {
    match check.changed {
        None => Some(stale(check, "too_large", None)),
        Some(changed) if changed > REFRESH_LIMIT => Some(stale(check, "too_many_changes", None)),
        _ if check
            .scan_ms
            .is_some_and(|ms| ms > SLOW_SCAN.as_millis() as u64) =>
        {
            Some(stale(check, "slow_sync", None))
        }
        _ if check.scan_ms.is_none() && check.files > UNTIMED_FILES => {
            Some(stale(check, "untimed_sync", None))
        }
        _ => None,
    }
}

fn stale(check: &Check, reason: &str, error: Option<String>) -> Outcome {
    let sync = sync_command(check.folder.as_deref());
    let what = match check.changed {
        Some(changed) => format!("{changed} {} changed since the last sync", files(changed)),
        None => "this folder changed since the last sync".to_string(),
    };
    let note = match (reason, &error) {
        ("busy", _) => format!("{what}; another graphicle process is syncing them"),
        ("slow_sync", _) => format!(
            "{what}; run {sync} (a sync of this folder takes over {:.1} s, too long to run before an answer)",
            SLOW_SCAN.as_secs_f64()
        ),
        ("untimed_sync", _) => format!(
            "{what}; run {sync} (this folder has {} files and how long its sync takes is not known yet; after that sync, a few changed files are synced before each answer)",
            check.files
        ),
        ("error", Some(error)) if check.folder.is_none() => format!(
            "this project's folder could not be checked for changes ({error}); run graphicle sync if files changed"
        ),
        (_, Some(error)) => format!("{what}; the automatic sync failed ({error}); run {sync}"),
        _ => format!("{what}; run {sync}"),
    };
    let mut report = json!({"status":"stale","changed":check.changed,"reason":reason,
        "sample":check.sample,"note":note});
    if let Some(error) = error {
        report["error"] = json!(error);
    }
    Outcome {
        report: Some(report),
    }
}

fn files(count: usize) -> &'static str {
    if count == 1 { "file" } else { "files" }
}

/// `graphicle sync` in the folder itself, else with the folder named.
fn sync_command(folder: Option<&Path>) -> String {
    let here = std::env::current_dir()
        .ok()
        .and_then(|cwd| cwd.canonical().ok());
    match folder {
        Some(folder) if !here.is_some_and(|here| here.starts_with(folder)) => {
            let text = folder.to_string_lossy();
            if text.contains(|c: char| !(c.is_ascii_alphanumeric() || "/._-+".contains(c))) {
                format!("graphicle sync '{}'", text.replace('\'', r"'\''"))
            } else {
                format!("graphicle sync {text}")
            }
        }
        _ => "graphicle sync".to_string(),
    }
}

/// The refreshed project's code graph within `wait`: `current` when no
/// projection was needed, `built` when it finished in time, `background`
/// when a `graphicle build-graph` process (started here, or another
/// process's) is still at it, `queued` when nothing may build it here (the
/// next `ask`, `sync` or `graphicle mcp` does), `failed`, or `none`.
fn graph_within(store: &Store, session: &Session, project: &str, wait: Duration) -> &'static str {
    let report = |status: &str| -> &'static str {
        match status {
            "current" => "current",
            "running" => "background",
            "failed" => "failed",
            "queued" => "queued",
            _ => "none",
        }
    };
    let Ok(first) = local::graph_report(store, session, project) else {
        return "queued";
    };
    match s(&first, "status") {
        "queued" if BACKGROUND_BUILDS.load(Ordering::Relaxed) => {
            if local::spawn_graph_build(&store.directory, project).is_err() {
                return "queued";
            }
        }
        "running" => {}
        status => return report(status),
    }
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        match local::graph_report(store, session, project) {
            Ok(now) if now["status"] == "current" => return "built",
            Ok(now) if now["status"] == "failed" => return "failed",
            Ok(_) => {}
            Err(_) => return "queued",
        }
    }
    "background"
}

/// The refresh lock of `folder` in the data directory `store`
/// (`fresh/<digest>.lock`, an advisory lock the system releases when the
/// process ends), waiting up to `wait`; `None` when another process holds
/// it all that time.
fn lock(store: &Path, folder: &Path, wait: Duration) -> Result<Option<std::fs::File>> {
    lock_as(store, folder, "lock", wait)
}

/// [`lock`] by another name for the same folder (`fresh/<digest>.<name>`).
fn lock_as(
    store: &Path,
    folder: &Path,
    name: &str,
    wait: Duration,
) -> Result<Option<std::fs::File>> {
    let directory = store.join("fresh");
    std::fs::create_dir_all(&directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
    }
    let digest = crate::digest(&json!(folder.to_string_lossy()));
    let path = directory.join(format!("{}.{name}", &digest[..32]));
    if path
        .symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_symlink())
    {
        return Err(Error::conflict("A freshness lock is a symlink"));
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)?;
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// This process's turn among the quiet syncs of its folder ([`quiet_turn`]).
static TURN: Mutex<Option<std::fs::File>> = Mutex::new(None);

/// Whether this quiet sync of `path` should go on, asked before it opens the
/// store. Every commit starts one, and while the store is busy each would
/// wait to do the same. So one runs, one waits for it (at most as long as a
/// sync waits for the store), and any other leaves at once: the one that
/// waits looks at the folder only after its turn has come, and then finds
/// what every commit before that changed. The turn ends when the folder is
/// synced, before its graph is built, or with the process.
pub fn quiet_turn(directory: &Path, path: Option<&Path>) -> bool {
    let folder = path.unwrap_or(Path::new("."));
    // What cannot be told here is left to the sync itself.
    if crate::db::read_only() || refuse_folder_leading_away(folder).is_err() {
        return true;
    }
    let Ok(folder) = folder.canonical() else {
        return true;
    };
    let slot = |name: &str, wait: Duration| lock_as(directory, &folder, name, wait);
    let turn = match slot("turn", Duration::ZERO) {
        Ok(Some(turn)) => turn,
        Err(_) => return true,
        Ok(None) => {
            let next = match slot("next", Duration::ZERO) {
                Ok(Some(next)) => next,
                Err(_) => return true,
                Ok(None) => return false,
            };
            let turn = match slot("turn", local::GRAPH_WAIT) {
                Ok(Some(turn)) => turn,
                Err(_) => return true,
                Ok(None) => return false,
            };
            // Before this process looks at the folder: a commit from here
            // on finds the place free.
            drop(next);
            turn
        }
    };
    *TURN.lock().unwrap_or_else(PoisonError::into_inner) = Some(turn);
    true
}

/// `graphicle sync PATH --quiet`, which the git hooks run: nothing when the
/// folder is not a project's (a hook never creates one) or has not changed
/// since its last sync; otherwise the sync and the code graph `graphicle
/// sync` runs (`--no-graph` and `--background` as there), printing nothing
/// and leaving the saved default project as it is. In writing mode it waits
/// for another process syncing the same folder (at most two minutes), then
/// checks again, so two hooks never sync one folder at once. When git alone
/// moved (a commit, a staged file) and no file changed, it records the new
/// git state, so the next check is one `git status` again.
pub fn sync_quiet(
    store: &Store,
    session: &Session,
    path: &Path,
    requested: Option<&str>,
    no_graph: bool,
    background: bool,
) -> Result<()> {
    sync_quiet_options(store, session, path, requested, no_graph, background, true)
}

/// [`sync_quiet`] with explicit control over whether workspace-wide `link`
/// jobs are drained locally (`drain_links`).
pub fn sync_quiet_options(
    store: &Store,
    session: &Session,
    path: &Path,
    requested: Option<&str>,
    no_graph: bool,
    background: bool,
    drain_links: bool,
) -> Result<()> {
    // The Git hooks name the project folder: one that a pull turned into a
    // link to another machine is not followed to make it canonical.
    refuse_folder_leading_away(path)?;
    if crate::db::read_only() {
        return Err(Error::bad(crate::db::READ_ONLY_REFUSAL));
    }
    let folder = path.canonical()?;
    if !folder.is_dir() {
        return Err(Error::bad("Choose a project folder"));
    }
    let Some(project) = folder_project(store, session, &folder, requested)? else {
        return Ok(());
    };
    let lock = if crate::db::read_only() {
        // Read-only mode syncs nothing and takes no lock file.
        None
    } else {
        let Some(lock) = lock(&store.directory, &folder, QUIET_WAIT)? else {
            // Another process has been syncing this folder all along; its
            // sync covers this change too, or the next hook's does.
            return Ok(());
        };
        Some(lock)
    };
    let check = check_folder(store, session, &project, &folder)?;
    if check.state == State::Fresh {
        rebaseline(store, session, &folder, &check)?;
        upgrade_index(store, &project);
        return Ok(());
    }
    let synced = crate::sync_wait::patiently(store, local::GRAPH_WAIT, false, || {
        local::sync_folder(store, session, &folder, Some(&project))
    })?;
    drop(lock);
    TURN.lock().unwrap_or_else(PoisonError::into_inner).take();
    let repository = s(&synced, "repository_id").to_string();
    if no_graph {
        return Ok(());
    }
    if background {
        if local::graph_report(store, session, &repository)?["status"] == "queued" {
            local::spawn_graph_build(&store.directory, &repository)?;
        }
        return Ok(());
    }
    local::build_graph_options(store, session, &repository, false, drain_links)?;
    Ok(())
}

/// Run a sync of `folder` (`sync`, `setup`, `doctor --fix`, `open PATH`)
/// under the folder's lock, the one the Git hooks' `sync --quiet` and the
/// refresh before an answer take. In writing mode it waits (at most two
/// minutes) for another process syncing the folder, then syncs, which
/// replays when that process left nothing to do; read-only mode takes no
/// lock. A sync that still finds a newer one finished first (a sync of the
/// same project from another path) runs once more.
pub fn locked<T>(store: &Store, folder: &Path, mut sync: impl FnMut() -> Result<T>) -> Result<T> {
    // Not made canonical through a link to another machine.
    refuse_folder_leading_away(folder)?;
    let folder = folder.canonical()?;
    // Read-only mode syncs nothing and takes no lock file.
    let mut held = None;
    if !crate::db::read_only() {
        held = lock(&store.directory, &folder, Duration::ZERO)
            .ok()
            .flatten();
        if held.is_none() {
            use std::io::IsTerminal;
            if std::io::stderr().is_terminal() {
                eprintln!(
                    "graphicle: another graphicle process is syncing {}; waiting for it...",
                    crate::terminal::tilde(&folder)
                );
            }
            // Past the wait, sync anyway: the store's own check keeps it
            // correct.
            held = lock(&store.directory, &folder, QUIET_WAIT).ok().flatten();
        }
    }
    let _lock = held;
    // A store another process is writing is waited for, as its graph is.
    let mut sync = || crate::sync_wait::patiently(store, local::GRAPH_WAIT, true, &mut sync);
    match sync() {
        Err(error)
            if error.status == axum::http::StatusCode::CONFLICT
                && error.message.contains("newer sync finished first") =>
        {
            sync()
        }
        other => other,
    }
}

/// The project registered for exactly `folder`, the one a sync of it goes
/// into: `requested` when it names that same project, else the folder's
/// own. `None` for a folder never synced or synced into another project.
fn folder_project(
    store: &Store,
    session: &Session,
    folder: &Path,
    requested: Option<&str>,
) -> Result<Option<String>> {
    let cwd = std::env::current_dir().ok();
    store.authorized_read(&session.workspace, &session.capability, "read", |db, p| {
        let Some(row) = one(
            db,
            "SELECT repository_id FROM repo_folders WHERE workspace_id=? AND folder_key=?",
            params![p.workspace, crate::folders::folder_key(folder)],
        )?
        else {
            return Ok(None);
        };
        let own = s(&row, "repository_id").to_string();
        if let Some(value) = requested
            && crate::folders::requested(db, p, value, cwd.as_deref(), true)? != own
        {
            return Ok(None);
        }
        Ok(crate::graph_projection::repo_readable(db, p, &own)?.then_some(own))
    })
}

/// After `graphicle setup` wrote its own files into `folder` (canonical):
/// when every file changed since the project's last sync is one of
/// `written` (folder-relative) and a sync would read each as the snapshot
/// holds it (left out, or without Graphicle's lines;
/// [`local::sync_view`]), record the folder's new state over the same
/// snapshot and return true, so no sync is needed and the next answer finds
/// the folder up to date. Otherwise false: the caller syncs.
pub fn absorb_own_writes(
    store: &Store,
    session: &Session,
    project: &str,
    folder: &Path,
    written: &[String],
) -> Result<bool> {
    if crate::db::read_only() {
        return Err(Error::bad(crate::db::READ_ONLY_REFUSAL));
    }
    // The record's time comes after the margin a scan re-reads files in.
    std::thread::sleep(Duration::from_nanos(MARGIN_NS as u64 + 5_000_000));
    let check = check_folder(store, session, project, folder)?;
    match check.state {
        State::Fresh => return Ok(true),
        State::Changed if check.record.is_some() && check.method == "scan" => {}
        _ => return Ok(false),
    }
    // The sample is every changed file only when there are few.
    let Some(changed) = check.changed else {
        return Ok(false);
    };
    if changed > check.sample.len() {
        return Ok(false);
    }
    let heads =
        store.authorized_read(&session.workspace, &session.capability, "read", |db, _| {
            crate::store::heads(db, project)
        })?;
    for relative in &check.sample {
        if !written.contains(relative) {
            return Ok(false);
        }
        let same = match (local::sync_view(folder, relative), heads.get(relative)) {
            (Some(None), None) => true,
            (Some(Some(text)), Some(sha)) => {
                graphicle_memory::text::sha256(text.as_bytes()) == *sha
            }
            _ => false,
        };
        if !same {
            return Ok(false);
        }
    }
    rebaseline(store, session, folder, &check)?;
    Ok(true)
}

/// After a fresh scan whose git signature moved (a commit, a checkout of the
/// same files, a staged file): record the new signature and the scan's time
/// with the same snapshot. Only over a record of this snapshot, whose time
/// is a sync's start, never over a folder's last sync time.
fn rebaseline(store: &Store, session: &Session, folder: &Path, check: &Check) -> Result<()> {
    if crate::db::read_only() {
        return Err(Error::bad(crate::db::READ_ONLY_REFUSAL));
    }
    let Some(record) = &check.record else {
        return Ok(());
    };
    if check.method != "scan" {
        return Ok(());
    }
    let updated = Record {
        since_ns: check.since_ns,
        git: check.git.clone(),
        ..record.clone()
    };
    store.authorized(
        &session.workspace,
        &session.capability,
        "collect",
        |db, p| {
            // Only while the project still has the snapshot the scan compared.
            let current: Option<String> = db
                .query_row(
                    "SELECT snapshot FROM repo_projects WHERE id=?",
                    [check.project.as_str()],
                    |row| row.get(0),
                )
                .ok();
            if current.as_deref() == Some(record.snapshot.as_str()) {
                write_record(db, &p.workspace, folder, &updated)?;
            }
            Ok(())
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_lists_the_folders_entries_with_their_paths() {
        let output = [
            "# branch.oid 0123456789abcdef0123456789abcdef01234567",
            "# branch.head main",
            "1 .M N... 100644 100644 100644 aaaa bbbb app/a.py",
            "1 M. N... 100644 100644 100644 aaaa bbbb app/with space.py",
            "2 R. N... 100644 100644 100644 aaaa bbbb R100 app/new.py",
            "app/old.py",
            "u UU N... 100644 100644 100644 100644 aaaa bbbb cccc app/conflict.py",
            "? app/notes.md",
            "? app/nested/",
            "? app/node_modules/x.js",
            "? app/build/out.py",
            "? other/b.py",
            "! app/ignored.log",
        ]
        .join("\0")
            + "\0";
        let (head, entries, ignored) = porcelain(output.as_bytes(), "app");
        assert_eq!(head, "0123456789abcdef0123456789abcdef01234567");
        assert!(!ignored);
        let paths: Vec<&str> = entries.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "a.py",
                "with space.py",
                "new.py",
                "conflict.py",
                "notes.md",
                "nested"
            ]
        );
        assert!(entries[0].1.starts_with(b"1 .M"));
        // At the top level every path is the folder's.
        let (_, top, _) = porcelain(output.as_bytes(), "");
        assert!(top.iter().any(|(path, _)| path == "other/b.py"));
        assert!(top.iter().any(|(path, _)| path == "app/a.py"));
        assert!(!top.iter().any(|(path, _)| path.contains("node_modules")));
        // A new repository has no commit.
        let (head, entries, _) = porcelain(b"# branch.oid (initial)\0? a.py\0", "");
        assert_eq!(head, "(initial)");
        assert_eq!(entries.len(), 1);
        // A folder the repository ignores, itself or through a folder above.
        for listed in ["! scratch/\0", "! scratch/notes/\0"] {
            let (_, entries, ignored) = porcelain(listed.as_bytes(), "scratch/notes");
            assert!(ignored && entries.is_empty(), "{listed}");
        }
        let (_, _, ignored) =
            porcelain(b"! scratch-old/\0! scratch/notes/x.log\0", "scratch/notes");
        assert!(!ignored);
    }

    #[test]
    fn modes_parse_and_the_environment_wins() {
        assert_eq!(Mode::parse("auto").unwrap(), Mode::Auto);
        assert_eq!(Mode::parse(" OFF ").unwrap(), Mode::Off);
        assert!(Mode::parse("sometimes").is_err());
        let config: model::Config = serde_json::from_value(json!({"freshness":"off"})).unwrap();
        assert_eq!(config.freshness, Some(Mode::Off));
        assert!(serde_json::from_value::<model::Config>(json!({"freshness":"never"})).is_err());
        // Unset, the configuration is written as before.
        let plain = serde_json::to_value(model::Config::default()).unwrap();
        assert!(plain.get("freshness").is_none());
        if std::env::var_os("GRAPHICLE_FRESHNESS").is_none() {
            assert_eq!(mode(&config), Mode::Off);
            assert_eq!(mode(&model::Config::default()), Mode::Auto);
        }
    }

    #[test]
    fn a_scan_counts_files_changed_after_its_time_and_synced_files_gone() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().canonical().unwrap();
        let store = folder.join("data");
        std::fs::create_dir_all(store.join("gf-cache")).unwrap();
        std::fs::write(folder.join("old.py"), "x = 1\n").unwrap();
        std::fs::write(folder.join(".env"), "TOKEN=1\n").unwrap();
        std::fs::write(folder.join("README.md"), "# Readme\n").unwrap();
        std::fs::create_dir_all(folder.join("node_modules")).unwrap();
        std::fs::write(folder.join("node_modules/dep.js"), "1\n").unwrap();
        std::thread::sleep(Duration::from_millis(60));
        let since = now_ns();
        std::thread::sleep(Duration::from_millis(60));
        std::fs::write(folder.join("new.py"), "y = 2\n").unwrap();
        std::fs::write(folder.join("data/reviews.sqlite3"), "store").unwrap();
        std::fs::write(folder.join("node_modules/dep.js"), "2\n").unwrap();
        std::fs::write(folder.join(".env"), "TOKEN=2\n").unwrap();
        let sha = |text: &str| graphicle_memory::text::sha256(text.as_bytes());
        let heads: BTreeMap<String, String> = [
            ("old.py", sha("x = 1\n")),
            ("README.md", sha("# Readme\n")),
            ("gone.py", sha("z = 0\n")),
            ("data/models.json", sha("{}")),
        ]
        .into_iter()
        .map(|(path, sha)| (path.to_string(), sha))
        .collect();
        let changed = scan(&folder, &store, since, &heads, &BTreeSet::new()).unwrap();
        assert_eq!(
            changed.into_iter().collect::<Vec<_>>(),
            ["gone.py", "new.py"],
            "the data directory, credentials and skipped folders never count"
        );
        // Nothing after now; within the margin the content decides.
        let later = now_ns() + 2 * MARGIN_NS;
        let mut heads: BTreeMap<String, String> = [
            ("old.py", sha("x = 1\n")),
            ("README.md", sha("# Readme\n")),
            ("new.py", sha("y = 2\n")),
        ]
        .into_iter()
        .map(|(path, sha)| (path.to_string(), sha))
        .collect();
        assert!(
            scan(&folder, &store, later, &heads, &BTreeSet::new())
                .unwrap()
                .is_empty()
        );
        // A clock read just after new.py was written.
        let written = changed_ns(&std::fs::symlink_metadata(folder.join("new.py")).unwrap());
        let just_after = written + MARGIN_NS / 2;
        assert!(
            scan(&folder, &store, just_after, &heads, &BTreeSet::new())
                .unwrap()
                .is_empty()
        );
        // A binary the last sync left out is rewritten: nothing to sync.
        let binaries: BTreeSet<String> = ["new.py".to_string()].into();
        let synced: BTreeMap<String, String> = heads
            .iter()
            .filter(|(path, _)| *path != "new.py")
            .map(|(path, sha)| (path.clone(), sha.clone()))
            .collect();
        assert!(
            scan(&folder, &store, since, &synced, &binaries)
                .unwrap()
                .is_empty()
        );
        heads.insert("new.py".into(), sha("y = 1\n"));
        assert_eq!(
            scan(&folder, &store, just_after, &heads, &BTreeSet::new())
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>(),
            ["new.py"]
        );
    }

    #[test]
    fn notes_say_what_happened_and_the_command_that_syncs() {
        let mut check = Check::without("p", State::Changed, Some(PathBuf::from("/nowhere/app")));
        check.changed = Some(250);
        let outcome = stale(&check, "too_many_changes", None);
        let report = outcome.report().unwrap();
        assert_eq!(report["status"], "stale");
        assert_eq!(report["changed"], 250);
        assert_eq!(
            outcome.note().unwrap(),
            "250 files changed since the last sync; run graphicle sync /nowhere/app"
        );
        check.changed = Some(1);
        check.folder = Some(PathBuf::from("/nowhere/my app"));
        let busy = stale(&check, "error", Some("store busy".into()));
        assert_eq!(
            busy.note().unwrap(),
            "1 file changed since the last sync; the automatic sync failed (store busy); run graphicle sync '/nowhere/my app'"
        );
        assert_eq!(busy.report().unwrap()["error"], "store busy");
        check.changed = None;
        assert!(
            stale(&check, "too_large", None)
                .note()
                .unwrap()
                .starts_with("this folder changed since the last sync; run graphicle sync")
        );
        // A folder whose sync time was never recorded: refreshed when small,
        // a stale note with the reason when large.
        let mut untimed = Check::without("p", State::Changed, Some(PathBuf::from("/nowhere/app")));
        untimed.changed = Some(3);
        untimed.files = UNTIMED_FILES;
        assert!(too_much(&untimed).is_none());
        untimed.files = UNTIMED_FILES + 1;
        let note = too_much(&untimed).unwrap();
        assert_eq!(note.report().unwrap()["reason"], "untimed_sync");
        assert!(
            note.note().unwrap().contains("this folder has 2001 files"),
            "{note:?}"
        );
        untimed.scan_ms = Some(200);
        assert!(
            too_much(&untimed).is_none(),
            "a recorded quick sync refreshes"
        );
        // A check that failed before it knew the folder says so.
        let failed = stale(
            &Check::without("p", State::Changed, None),
            "error",
            Some("disk full".into()),
        );
        assert_eq!(
            failed.note().unwrap(),
            "this project's folder could not be checked for changes (disk full); run graphicle sync if files changed"
        );
        // Beside the packet's own `freshness` (reviewed memory), never over it.
        let mut value = json!({"answer":1,"freshness":{"stale_count":0}});
        busy.attach(&mut value);
        assert_eq!(value["folder_freshness"]["reason"], "error");
        assert_eq!(value["freshness"], json!({"stale_count":0}));
        Outcome::default().attach(&mut value);
        assert_eq!(value["folder_freshness"]["reason"], "error");
    }

    #[test]
    fn mcp_replies_carry_the_report_in_both_forms() {
        let check = Check {
            changed: Some(3),
            ..Check::without("p", State::Changed, None)
        };
        let outcome = stale(&check, "too_many_changes", None);
        let packet = json!({"evidence":[],"freshness":{"stale_count":0}});
        let mut reply = json!({"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":packet.to_string()}],"structuredContent":packet,"isError":false}});
        outcome.attach_mcp(&mut reply);
        assert_eq!(
            reply["result"]["structuredContent"]["folder_freshness"]["changed"],
            3
        );
        let text: Value =
            serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(text["folder_freshness"]["status"], "stale");
        assert_eq!(text["evidence"], json!([]));
        assert_eq!(text["freshness"], json!({"stale_count":0}));
        // A list result gets the note as a text item of its own.
        let mut listed = json!({"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"[1,2]"}],"structuredContent":{"items":[1,2]},"isError":false}});
        outcome.attach_mcp(&mut listed);
        assert_eq!(listed["result"]["content"][0]["text"], "[1,2]");
        assert!(
            listed["result"]["content"][1]["text"]
                .as_str()
                .unwrap()
                .starts_with("graphicle: 3 files changed")
        );
        // Errors and quiet outcomes leave the reply as it was.
        let error = json!({"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"no"}],"isError":true}});
        let mut unchanged = error.clone();
        outcome.attach_mcp(&mut unchanged);
        assert_eq!(unchanged, error);
        let mut quiet = reply.clone();
        Outcome::default().attach_mcp(&mut quiet);
        assert_eq!(quiet, reply);
    }

    #[test]
    fn a_work_tree_moved_elsewhere_is_scanned_instead() {
        let ok = |dir: &Path, args: &[&str]| {
            std::process::Command::new("git")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .is_ok_and(|out| out.status.success())
        };
        let dir = tempfile::tempdir().unwrap();
        let tmp = graphicle::path_guard::resolve_missing(dir.path()).unwrap();
        let store = tempfile::tempdir().unwrap();
        let repo = tmp.join("app");
        std::fs::create_dir_all(&repo).unwrap();
        if !ok(&repo, &["init", "-q"]) {
            return;
        }
        std::fs::write(repo.join("lib.rs"), "fn main() {}\n").unwrap();
        assert!(git_state(&repo, store.path()).is_some());
        // git would work in `app/wt` and list names relative to it, while
        // the check reads them under `app`.
        std::fs::create_dir_all(repo.join("wt")).unwrap();
        assert!(ok(&repo, &["config", "core.worktree", "../wt"]));
        assert!(git_state(&repo, store.path()).is_none());
        assert!(ok(&repo, &["config", "--unset", "core.worktree"]));
        assert!(git_state(&repo, store.path()).is_some());
        // An empty `.git` folder that git passes over: git works in `app`,
        // while the check would take `app/inner` for the top.
        let inner = repo.join("inner");
        std::fs::create_dir_all(inner.join(".git")).unwrap();
        std::fs::write(inner.join("a.rs"), "fn a() {}\n").unwrap();
        assert!(git_state(&inner, store.path()).is_none());
    }

    /// git in `dir`, with the user's and the system's config left out.
    fn test_git(dir: &Path, args: &[&str]) -> bool {
        std::process::Command::new("git")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .is_ok_and(|out| out.status.success())
    }

    /// Index entry names that are not plain (a root, `..`, and on Windows a
    /// UNC or drive spelling) stop the check before `git status` runs.
    #[test]
    fn index_names_that_are_not_plain_stop_the_check() {
        let entry = |name: &str| format!("100644 {} 0\t{name}\0", "0".repeat(40));
        let ok = format!("{}{}", entry("a/b.rs"), entry("c.rs"));
        let staged = parse_staged(ok.as_bytes()).unwrap();
        assert_eq!(staged.len(), 2);
        assert!(!staged[0].gitlink);
        let link = format!("160000 {} 0\tsub\0", "0".repeat(40));
        assert!(parse_staged(link.as_bytes()).unwrap()[0].gitlink);
        let mut bad = vec!["../x", "/abs", "a/../b", "./a"];
        if cfg!(windows) {
            bad.extend([r"\\graphicle-test.invalid\share\x", "C:x", r"a\b"]);
        }
        for name in bad {
            let text = format!("{}{}", entry("fine.rs"), entry(name));
            assert!(parse_staged(text.as_bytes()).is_none(), "{name}");
        }
        assert_eq!(
            join_parts(Path::new("base"), Path::new("a/b")),
            Path::new("base").join("a").join("b")
        );
        #[cfg(windows)]
        assert_eq!(
            join_parts(Path::new(r"\\?\C:\x"), Path::new("a/b")),
            Path::new(r"\\?\C:\x\a\b")
        );
    }

    /// An untracked folder whose `.git` leads to another machine stops the
    /// check (git reads it while it lists untracked files), in an ignored
    /// folder as well; git does not enter an ignored folder, so a `.git`
    /// deeper in one does not. A submodule path that is a link is checked
    /// where the link leads.
    #[cfg(unix)]
    #[test]
    fn untracked_and_linked_repositories_that_lead_away_stop_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = graphicle::path_guard::resolve_missing(dir.path()).unwrap();
        let store = tempfile::tempdir().unwrap();
        let repo = tmp.join("app");
        std::fs::create_dir_all(&repo).unwrap();
        if !test_git(&repo, &["init", "-q"]) {
            return;
        }
        std::fs::write(repo.join("lib.rs"), "fn main() {}\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "ignored/\n").unwrap();
        assert!(test_git(&repo, &["add", "lib.rs", ".gitignore"]));
        assert!(test_git(&repo, &["commit", "-qm", "x"]));
        assert!(git_state(&repo, store.path()).is_some());
        let away = "gitdir: \\\\graphicle-test.invalid\\share\\g\n";
        for place in ["untracked", "untracked/deeper", "ignored"] {
            let folder = repo.join(place);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(".git"), away).unwrap();
            assert!(git_state(&repo, store.path()).is_none(), "{place}");
            std::fs::remove_file(folder.join(".git")).unwrap();
        }
        assert!(git_state(&repo, store.path()).is_some());
        std::fs::create_dir_all(repo.join("ignored/deeper")).unwrap();
        std::fs::write(repo.join("ignored/deeper/.git"), away).unwrap();
        assert!(git_state(&repo, store.path()).is_some());

        // A gitlink whose path is a link to a folder under a `.git` that
        // leads away.
        let elsewhere = tmp.join("elsewhere");
        std::fs::create_dir_all(elsewhere.join("leaf")).unwrap();
        std::fs::write(elsewhere.join(".git"), away).unwrap();
        let oid = "0123456789abcdef0123456789abcdef01234567";
        assert!(test_git(
            &repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{oid},sub")
            ]
        ));
        std::os::unix::fs::symlink(elsewhere.join("leaf"), repo.join("sub")).unwrap();
        let staged = staged_entries(&repo).unwrap();
        assert!(!submodules_are_local(&repo, &staged));
        assert!(git_state(&repo, store.path()).is_none());
    }

    /// The submodule-link check with a Windows junction: a gitlink path
    /// that is a junction to a folder under a `.git` that leads away stops
    /// the check.
    #[cfg(windows)]
    #[test]
    fn a_submodule_junction_is_checked_where_it_leads() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = graphicle::path_guard::resolve_missing(dir.path()).unwrap();
        let repo = tmp.join("app");
        std::fs::create_dir_all(&repo).unwrap();
        if !test_git(&repo, &["init", "-q"]) {
            return;
        }
        let elsewhere = tmp.join("elsewhere");
        std::fs::create_dir_all(elsewhere.join("leaf")).unwrap();
        std::fs::write(
            elsewhere.join(".git"),
            "gitdir: \\\\graphicle-test.invalid\\share\\g\n",
        )
        .unwrap();
        let oid = "0123456789abcdef0123456789abcdef01234567";
        assert!(test_git(
            &repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{oid},sub")
            ]
        ));
        let made = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(repo.join("sub"))
            .arg(elsewhere.join("leaf"))
            .output()
            .is_ok_and(|out| out.status.success());
        if !made {
            return;
        }
        let staged = staged_entries(&repo).unwrap();
        assert!(!submodules_are_local(&repo, &staged));
    }

    /// A command that runs past its time is killed and waited for, on every
    /// platform, and the call returns soon after.
    #[test]
    fn a_command_past_its_time_is_killed() {
        #[cfg(unix)]
        let mut command = {
            let mut command = std::process::Command::new("sleep");
            command.arg("30");
            command
        };
        #[cfg(windows)]
        let mut command = {
            let mut command = std::process::Command::new("ping");
            command.args(["-n", "30", "127.0.0.1"]);
            command
        };
        let started = Instant::now();
        assert!(run_bounded(&mut command, None, Duration::from_millis(300)).is_none());
        assert!(started.elapsed() < Duration::from_secs(10));
        // A command that ends in time gives its status and output.
        #[cfg(unix)]
        let mut quick = {
            let mut command = std::process::Command::new("cat");
            command.arg("-");
            command
        };
        #[cfg(windows)]
        let mut quick = {
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "more"]);
            command
        };
        let (status, output) =
            run_bounded(&mut quick, Some(b"hello".to_vec()), Duration::from_secs(10)).unwrap();
        assert!(status.success());
        assert!(String::from_utf8_lossy(&output).contains("hello"));
    }

    /// A synced file the sync no longer reads (here a link) counts as
    /// changed without its content being read.
    #[cfg(unix)]
    #[test]
    fn a_synced_file_now_a_link_counts_as_changed() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = graphicle::path_guard::resolve_missing(dir.path()).unwrap();
        let store = tempfile::tempdir().unwrap();
        let folder = tmp.join("f");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(tmp.join("target.rs"), "x").unwrap();
        std::os::unix::fs::symlink(
            format!("/{}", tmp.join("target.rs").display()),
            folder.join("a.rs"),
        )
        .unwrap();
        let heads = BTreeMap::from([("a.rs".to_string(), "0".repeat(64))]);
        let changed = scan(&folder, store.path(), i64::MAX, &heads, &BTreeSet::new()).unwrap();
        assert!(changed.contains("a.rs"));
    }

    /// 0.1.21 review (r2): an index out of git's sorted order is refused
    /// (git looks folders up in it by binary search, so it would take a
    /// tracked folder for an untracked one), and on Windows so is a name
    /// with a part ending in a dot or a space.
    #[test]
    fn an_index_out_of_order_stops_the_check() {
        let entry = |name: &str| format!("100644 {} 0\t{name}\0", "0".repeat(40));
        let sorted = format!("{}{}{}", entry("a-b.rs"), entry("a/x.rs"), entry("z.txt"));
        assert_eq!(parse_staged(sorted.as_bytes()).unwrap().len(), 3);
        // Stages of one conflicted file share its name.
        let stages = format!("{}{}", entry("c.rs"), entry("c.rs"));
        assert_eq!(parse_staged(stages.as_bytes()).unwrap().len(), 2);
        let crafted = format!("{}{}", entry("z.txt"), entry("evil/a.txt"));
        assert!(parse_staged(crafted.as_bytes()).is_none());
        let trimmed = entry("ign/sub.");
        assert_eq!(parse_staged(trimmed.as_bytes()).is_none(), cfg!(windows));
        let spaced = entry("ign /x");
        assert_eq!(parse_staged(spaced.as_bytes()).is_none(), cfg!(windows));
    }

    /// 0.1.21 review (r2): an ignore, attributes or submodules file that is
    /// a link to another machine, which git would read as it lists the
    /// folder (at the top, in a folder above a synced subfolder, or in an
    /// untracked folder it enters), makes the check scan before git runs.
    #[cfg(unix)]
    #[test]
    fn git_files_in_the_tree_that_lead_away_stop_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = graphicle::path_guard::resolve_missing(dir.path()).unwrap();
        let store = tempfile::tempdir().unwrap();
        let repo = tmp.join("app");
        std::fs::create_dir_all(repo.join("pkg")).unwrap();
        if !test_git(&repo, &["init", "-q"]) {
            return;
        }
        std::fs::write(repo.join("pkg/lib.rs"), "fn main() {}\n").unwrap();
        assert!(test_git(&repo, &["add", "pkg/lib.rs"]));
        assert!(test_git(&repo, &["commit", "-qm", "x"]));
        std::fs::write(tmp.join("rules"), "*.tmp\n").unwrap();
        let away = format!("/{}", tmp.join("rules").display());
        assert!(git_state(&repo, store.path()).is_some());
        assert!(git_state(&repo.join("pkg"), store.path()).is_some());
        for place in [
            ".gitignore",
            ".gitattributes",
            ".gitmodules",
            "pkg/.gitignore",
            "untracked/.gitattributes",
        ] {
            let path = repo.join(place);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&away, &path).unwrap();
            assert!(git_state(&repo, store.path()).is_none(), "{place}");
            if !place.starts_with("untracked") {
                assert!(
                    git_state(&repo.join("pkg"), store.path()).is_none(),
                    "pkg: {place}"
                );
            }
            std::fs::remove_file(&path).unwrap();
        }
        assert!(git_state(&repo, store.path()).is_some());
    }

    /// Final review: a synced folder that is itself a gitlink (an
    /// unpopulated submodule), or lies inside one, has nothing listed inside
    /// it by git, so the check scans instead of reporting it fresh.
    #[cfg(unix)]
    #[test]
    fn a_folder_at_or_inside_a_gitlink_is_scanned() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = graphicle::path_guard::resolve_missing(dir.path()).unwrap();
        let repo = tmp.join("app");
        std::fs::create_dir_all(repo.join("pkg/deep")).unwrap();
        if !test_git(&repo, &["init", "-q"]) {
            return;
        }
        std::fs::write(repo.join("top.rs"), "fn main() {}\n").unwrap();
        assert!(test_git(&repo, &["add", "top.rs"]));
        let link = format!("160000,{},pkg", "1".repeat(40));
        assert!(test_git(
            &repo,
            &["update-index", "--add", "--cacheinfo", &link]
        ));
        assert!(staged_entries_in(&repo.join("pkg"), &repo).is_none());
        assert!(staged_entries_in(&repo.join("pkg/deep"), &repo).is_none());
    }

    /// 0.1.21 review (s2): index names git compares byte by byte (`a//b`,
    /// `a/./b`, a trailing `/`) are refused; a gitlink that is also a file
    /// or a folder of tracked files makes the check scan; an ignore file
    /// spelled in another case that is a link to another machine does too;
    /// and a subfolder's entries come from the whole index, named relative
    /// to it. On Unix `//x` is the local path `/x`.
    #[cfg(unix)]
    #[test]
    fn index_names_gitlinks_and_cased_git_files_are_read_as_git_reads_them() {
        let entry = |name: &str| format!("100644 {} 0\t{name}\0", "0".repeat(40));
        for name in ["a//b", "a/./b", "a/", "a/b/.", "a/b/.."] {
            let text = format!("{}{}", entry("0.rs"), entry(name));
            assert!(parse_staged(text.as_bytes()).is_none(), "{name}");
        }
        let fine = format!("{}{}", entry("a/.b"), entry("a/b..c"));
        assert_eq!(parse_staged(fine.as_bytes()).unwrap().len(), 2);

        let dir = tempfile::tempdir().unwrap();
        let tmp = graphicle::path_guard::resolve_missing(dir.path()).unwrap();
        std::fs::create_dir_all(tmp.join("sub")).unwrap();
        let staged = |names: &[(&str, bool)]| {
            names
                .iter()
                .map(|(name, gitlink)| Staged {
                    gitlink: *gitlink,
                    name: PathBuf::from(name),
                })
                .collect::<Vec<_>>()
        };
        assert!(untracked_repos_are_local(&tmp, &staged(&[("sub", true)])));
        for names in [
            &[("sub", true), ("sub/a.txt", false)][..],
            &[("sub", false), ("sub", true)][..],
        ] {
            assert!(
                !untracked_repos_are_local(&tmp, &staged(names)),
                "{names:?}"
            );
        }

        let store = tempfile::tempdir().unwrap();
        let repo = tmp.join("app");
        std::fs::create_dir_all(repo.join("pkg/inner")).unwrap();
        if !test_git(&repo, &["init", "-q"]) {
            return;
        }
        std::fs::write(repo.join("pkg/inner/lib.rs"), "fn main() {}\n").unwrap();
        std::fs::write(repo.join("top.rs"), "fn main() {}\n").unwrap();
        assert!(test_git(&repo, &["add", "pkg/inner/lib.rs", "top.rs"]));
        assert!(test_git(&repo, &["commit", "-qm", "x"]));
        let pkg = repo.join("pkg");
        let names = |entries: Vec<Staged>| {
            entries
                .into_iter()
                .map(|entry| entry.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(staged_entries_in(&pkg, &repo).unwrap()),
            [PathBuf::from("inner/lib.rs")]
        );
        assert_eq!(
            names(staged_entries_in(&pkg, &repo).unwrap()),
            names(staged_entries(&pkg).unwrap())
        );
        assert_eq!(names(staged_entries_in(&repo, &repo).unwrap()).len(), 2);
        std::fs::write(tmp.join("rules"), "*.tmp\n").unwrap();
        let away = format!("/{}", tmp.join("rules").display());
        assert!(git_state(&repo, store.path()).is_some());
        assert!(git_state(&pkg, store.path()).is_some());
        let cased = repo.join("untracked/.GitIgnore");
        std::fs::create_dir_all(cased.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&away, &cased).unwrap();
        assert!(git_state(&repo, store.path()).is_none());
        std::fs::remove_file(&cased).unwrap();
        assert!(git_state(&repo, store.path()).is_some());
    }

    /// 0.1.21 review (r2): a synced file that is now a link counts as
    /// changed without its target being read, also when its time falls in
    /// the margin where the content is compared, and the target holds the
    /// synced content.
    #[cfg(unix)]
    #[test]
    fn a_synced_file_now_a_link_is_not_read_in_the_margin() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = graphicle::path_guard::resolve_missing(dir.path()).unwrap();
        let store = tempfile::tempdir().unwrap();
        let folder = tmp.join("f");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(tmp.join("target.rs"), "x").unwrap();
        std::os::unix::fs::symlink(tmp.join("target.rs"), folder.join("a.rs")).unwrap();
        let at = changed_ns(&std::fs::symlink_metadata(folder.join("a.rs")).unwrap());
        let since = at + MARGIN_NS / 2;
        let heads = BTreeMap::from([("a.rs".to_string(), graphicle_memory::text::sha256(b"x"))]);
        let changed = scan(&folder, store.path(), since, &heads, &BTreeSet::new()).unwrap();
        assert!(changed.contains("a.rs"));
    }

    /// 0.1.21 (C9): a linked worktree on a network share, whose `.git`
    /// names its git folder by the share's path (as git writes it there),
    /// keeps the git check when the user chose the folder on that share; a
    /// git folder on another share, or the same worktree chosen as a local
    /// folder, makes the check scan instead. On Unix `//x` is the local
    /// `/x`, which stands in for a share.
    #[cfg(unix)]
    #[test]
    fn a_linked_worktree_on_the_users_share_keeps_the_git_check() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = graphicle::path_guard::resolve_missing(dir.path()).unwrap();
        let store = tempfile::tempdir().unwrap();
        let share = |path: &Path| PathBuf::from(format!("/{}", path.display()));
        let main = tmp.join("main");
        std::fs::create_dir_all(&main).unwrap();
        if !test_git(&main, &["init", "-q"]) {
            return;
        }
        std::fs::write(main.join("lib.rs"), "fn main() {}\n").unwrap();
        assert!(test_git(&main, &["add", "lib.rs"]));
        assert!(test_git(&main, &["commit", "-qm", "x"]));
        assert!(test_git(
            &main,
            &["worktree", "add", "-q", "--detach", "../wt"]
        ));
        let wt = tmp.join("wt");
        let dot_git = wt.join(".git");
        let gitdir = main.join(".git/worktrees/wt");
        assert!(gitdir.is_dir());
        std::fs::write(&dot_git, format!("gitdir: {}\n", share(&gitdir).display())).unwrap();
        // Looked at as a scan of that share looks, whatever other tests
        // scan meanwhile.
        let _scan = graphicle::extractors::markdown::enter_scan_root(Some(&share(&tmp)));
        let chosen = share(&wt);
        assert!(git_state(&chosen, store.path()).is_some());
        assert!(git_state(&wt, store.path()).is_none());
        std::fs::write(&dot_git, "gitdir: //graphicle-test.invalid/share/g\n").unwrap();
        assert!(git_state(&chosen, store.path()).is_none());
    }

    #[test]
    fn instants_read_as_nanoseconds() {
        assert_eq!(
            instant_ns("1970-01-01T00:00:01.000002Z"),
            Some(1_000_002_000)
        );
        assert_eq!(instant_ns("yesterday"), None);
    }
}
